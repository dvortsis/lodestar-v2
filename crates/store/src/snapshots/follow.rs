//! What a rollback's copy takes as it is in the store it replaces
//! (`super::purge_for_restore`): the choices made there.
//!
//! - **What follows:** every `settings` key that `crate::settings_class`
//!   lists as a choice, and each source's state (its row in `sources`, by
//!   plugin). Each becomes what the replaced store has, its absence
//!   included. The filter rules follow in `super::carry_rules`.
//! - **Values are copied raw.** What a value means, and whether it's
//!   valid, is for the version that reads it. One that isn't text, where
//!   text is expected, isn't copied as such: the key's
//!   [`Unreadable`] says what the copy gets, and
//!   [`unreadable_choices`] names those keys.
//! - **A store too old to know a key** says nothing by not holding it, so
//!   the copy keeps its own row. That goes by the store's schema
//!   ([`Class::Choice`]), never by the row alone.
//! - **A copy too old to know a key** takes the row all the same. Its
//!   version ignores it, and the next update finds it. So does a copy
//!   that doesn't hold the source: it gets the source's row, so that one
//!   switched off is still off when that version, or a later one, starts.
//! - **A source only the copy holds** keeps everything it has: the
//!   replaced store never knew it.
//! - **A source whose purge had begun** gets none of its settings, and
//!   stays off: its purge goes on in the restored store
//!   (`super::purges::carry`).
//! - **The cluster's rows** follow together or not at all: its keys, join
//!   tokens and certificates only make sense as one. So a certificate
//!   revoked in the store is revoked in the copy, and one the store never
//!   issued isn't known there. What can't be taken back stays: one revoked
//!   in the copy stays revoked, and a token used there stays used. If one
//!   of the store's rows can't be read ([`cluster_reads`]), the copy gets
//!   no cluster at all, so its workers join again. The next worker id never goes down.
//! - **A worker's own rows** follow for every worker id the store issued.
//!   The copy keeps its own for the others, and that it was purged.
//!
//! Written last, once every purge of the copy is done.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::types::{ToSqlOutput, ValueRef};
use rusqlite::{Connection, params};

use super::has_table;
use super::purges::{NEXT_WORKER_FLOOR_KEY, NEXT_WORKER_KEY, Records};
use crate::SourceState;
use crate::settings_class::{Class, Unreadable, V0_5_1, V0_6_0, class_of, listed};
use crate::sources::MAX_SOURCES;

/// A value as it's stored, text that isn't UTF-8 included.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub(crate) enum Raw {
    Null,
    Integer(i64),
    /// By its bits.
    Real(u64),
    Text(Vec<u8>),
    Blob(Vec<u8>),
}

impl From<ValueRef<'_>> for Raw {
    fn from(v: ValueRef<'_>) -> Raw {
        match v {
            ValueRef::Null => Raw::Null,
            ValueRef::Integer(n) => Raw::Integer(n),
            ValueRef::Real(n) => Raw::Real(n.to_bits()),
            ValueRef::Text(t) => Raw::Text(t.to_vec()),
            ValueRef::Blob(b) => Raw::Blob(b.to_vec()),
        }
    }
}

impl rusqlite::ToSql for Raw {
    fn to_sql(&self) -> rusqlite::Result<ToSqlOutput<'_>> {
        Ok(ToSqlOutput::Borrowed(match self {
            Raw::Null => ValueRef::Null,
            Raw::Integer(n) => ValueRef::Integer(*n),
            Raw::Real(n) => ValueRef::Real(f64::from_bits(*n)),
            Raw::Text(t) => ValueRef::Text(t),
            Raw::Blob(b) => ValueRef::Blob(b),
        }))
    }
}

impl Raw {
    pub(super) fn text(&self) -> Option<&str> {
        match self {
            Raw::Text(t) => std::str::from_utf8(t).ok(),
            _ => None,
        }
    }
}

/// The part of a choice's key that says whose it is.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Owner<'a> {
    /// A source's, by its plugin.
    Source(&'a str),
    /// The cluster's.
    Cluster,
    /// A worker's; `None` for an id that isn't one.
    Worker(Option<i64>),
    Other,
}

fn owner(key: &str) -> Owner<'_> {
    if let Some(rest) = key.strip_prefix("sources.") {
        // `sources.<what>.<plugin>`, and for a credential `/<name>` after
        // it: a plugin's id holds no `/`.
        let plugin = rest.split_once('.').map_or("", |(_, p)| p);
        return Owner::Source(plugin.split_once('/').map_or(plugin, |(p, _)| p));
    }
    if key.starts_with("cluster.") {
        return Owner::Cluster;
    }
    if let Some(rest) = key.strip_prefix("workers.") {
        return Owner::Worker(rest.split_once('.').and_then(|(_, id)| id.parse().ok()));
    }
    Owner::Other
}

/// Every choice `conn` holds in `settings`, by key.
fn choices(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Raw>> {
    let mut out = BTreeMap::new();
    if !has_table(conn, "settings")? {
        return Ok(out);
    }
    let mut stmt = conn.prepare("SELECT key, value FROM settings")?;
    let mut rows = stmt.query([])?;
    while let Some(row) = rows.next()? {
        // A key that isn't UTF-8 is none of the program's.
        if let Ok(key) = row.get_ref(0)?.as_str()
            && matches!(class_of(key), Some(Class::Choice { .. }))
        {
            out.insert(key.to_owned(), row.get_ref(1)?.into());
        }
    }
    Ok(out)
}

/// What the copy gets for `key`'s `value` in the store: `None` for
/// nothing.
fn kept(value: &Raw, unreadable: Unreadable) -> Option<Raw> {
    if value.text().is_some() {
        return Some(value.clone());
    }
    match unreadable {
        Unreadable::Nothing => None,
        Unreadable::AsItIs => Some(value.clone()),
        Unreadable::NoRoute => Some(Raw::Text(Vec::new())),
    }
}

/// Whether the cluster opens with these rows, as far as their form says:
/// `lodestar_cluster`'s coordinator reads all of them or none
/// (`Coordinator::from_rows`, whose tests hold the two together).
fn cluster_reads(rows: &BTreeMap<String, Raw>) -> bool {
    let mut parts = 0;
    let all = rows
        .iter()
        .filter(|(key, _)| owner(key) == Owner::Cluster)
        .all(|(key, value)| {
            let Some(text) = value.text() else {
                return false;
            };
            let fields: Vec<&str> = text.split_ascii_whitespace().collect();
            let hex = |s: &str| {
                !s.is_empty()
                    && s.len().is_multiple_of(2)
                    && s.bytes().all(|b| b.is_ascii_hexdigit())
            };
            let int = |s: &str| s.parse::<i64>().is_ok();
            let flag = |s: &str| matches!(s, "0" | "1");
            let kind = key.split('.').nth(1).unwrap_or_default();
            match (kind, key.as_str(), &fields[..]) {
                (_, "cluster.ca.current", ["v1", cert, sealed]) => {
                    parts += 1;
                    hex(cert) && hex(sealed)
                }
                (_, "cluster.ca.previous", ["v1", cert, sealed, until]) => {
                    hex(cert) && hex(sealed) && int(until)
                }
                (_, "cluster.server", ["v1", cert, sealed, until, issuer]) => {
                    parts += 1;
                    hex(cert) && hex(sealed) && int(until) && hex(issuer)
                }
                (_, NEXT_WORKER_KEY, [next]) => {
                    parts += 1;
                    next.parse::<u32>().is_ok()
                }
                ("cert", _, ["v1", worker, _, fp, issuer, until, revoked]) => {
                    worker.parse::<u32>().is_ok()
                        && hex(fp)
                        && hex(issuer)
                        && int(until)
                        && flag(revoked)
                }
                ("token", _, ["v1", hash, _, until, used, ca, rest @ ..]) => {
                    hex(hash)
                        && int(until)
                        && flag(used)
                        && hex(ca)
                        && match rest {
                            [] => true,
                            [key, worker, until, cert] => {
                                hex(key) && worker.parse::<u32>().is_ok() && int(until) && hex(cert)
                            }
                            _ => false,
                        }
                }
                _ => false,
            }
        });
    // Its own certificate, the coordinator's and the next id, or nothing.
    all && (parts == 3 || !rows.keys().any(|k| owner(k) == Owner::Cluster))
}

/// The store's `now` for a certificate or a join token the copy holds as
/// `then`: revoked, or used, if either is.
fn never_undone(key: &str, now: &Raw, then: Option<&Raw>) -> Raw {
    let taken = |v: &Raw| {
        let at = match key.split('.').nth(1) {
            Some("cert") => 6,
            Some("token") => 4,
            _ => return false,
        };
        v.text()
            .and_then(|t| t.split_ascii_whitespace().nth(at))
            .is_some_and(|f| f == "1")
    };
    match then {
        Some(then) if taken(then) && !taken(now) => then.clone(),
        _ => now.clone(),
    }
}

/// The store's standing `now` of a worker the copy holds as `then`, purged
/// if either says so: a purge is for good. (`lodestar`'s `quarantine` reads
/// the row, JSON.)
fn purged_still(
    conn: &Connection,
    now: Option<Raw>,
    then: Option<&Raw>,
) -> rusqlite::Result<Option<Raw>> {
    let purged = |v: Option<&Raw>| -> rusqlite::Result<Option<i64>> {
        let Some(text) = v.and_then(Raw::text) else {
            return Ok(None);
        };
        conn.query_row(
            "SELECT CASE WHEN json_valid(?1) AND json_type(?1, '$.purged_at') = 'integer'
                 THEN json_extract(?1, '$.purged_at') END",
            [text],
            |r| r.get(0),
        )
    };
    let Some(at) = purged(then)? else {
        return Ok(now);
    };
    if purged(now.as_ref())?.is_some() {
        return Ok(now);
    }
    let row = match now {
        None => "{\"v\":1,\"quarantined_at\":null,\"reason\":null}".to_owned(),
        Some(now) => match now.text() {
            Some(text) => text.to_owned(),
            None => return Ok(Some(now)),
        },
    };
    let row: Option<String> = conn.query_row(
        "SELECT CASE WHEN json_valid(?1) THEN json_set(?1, '$.purged_at', ?2) ELSE ?1 END",
        params![row, at],
        |r| r.get(0),
    )?;
    Ok(row.map(|r| Raw::Text(r.into_bytes())))
}

/// The choices in the store being replaced, `live`, whose value can't be
/// read, and which a restore therefore doesn't keep as they are: the start
/// of each one's key, never what comes after it.
pub fn unreadable_choices(live: &Connection) -> rusqlite::Result<BTreeSet<&'static str>> {
    let choices = choices(live)?;
    let cluster = (!cluster_reads(&choices)).then_some("cluster.");
    Ok(choices
        .into_iter()
        .filter(|(key, value)| match class_of(key) {
            Some(Class::Choice { unreadable, .. }) => {
                kept(value, unreadable).as_ref() != Some(value)
            }
            _ => false,
        })
        .filter_map(|(key, _)| Some(listed(&key)?.0))
        .chain(cluster)
        .collect())
}

/// A source's row in the store being replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Source {
    version: String,
    state: i64,
    added_at: i64,
}

/// Each source `conn` has registered, by plugin.
fn sources(conn: &Connection) -> rusqlite::Result<BTreeMap<String, Source>> {
    if !has_table(conn, "sources")? {
        return Ok(BTreeMap::new());
    }
    let mut stmt = conn.prepare("SELECT plugin, version, state, added_at FROM sources")?;
    let rows = stmt.query_map([], |r| {
        let source = Source {
            version: String::from_utf8_lossy(r.get_ref(1)?.as_bytes()?).into_owned(),
            state: r.get(2)?,
            added_at: r.get(3)?,
        };
        Ok((r.get_ref(0)?.as_str().ok().map(str::to_owned), source))
    })?;
    let mut out = BTreeMap::new();
    for row in rows {
        if let (Some(plugin), mut source) = row? {
            // A state no version knows stops a start: off.
            if !(0..=SourceState::Purged as i64).contains(&source.state) {
                source.state = SourceState::Disabled as i64;
            }
            out.insert(plugin, source);
        }
    }
    Ok(out)
}

/// What `copy` must become to follow `live`.
#[derive(Debug, Default)]
pub(super) struct Changes {
    /// Each `settings` key that differs, with its value, or `None` to
    /// remove it.
    settings: BTreeMap<String, Option<Raw>>,
    /// The lowest worker id the copy may issue, if it's to be raised.
    floor: Option<i64>,
    /// Each source whose state differs, or that the copy lacks, by plugin.
    sources: BTreeMap<String, Source>,
}

impl Changes {
    pub(super) fn is_empty(&self) -> bool {
        self.settings.is_empty() && self.sources.is_empty() && self.floor.is_none()
    }
}

pub(super) fn changes(
    copy: &Connection,
    live: &Connection,
    records: &Records,
) -> rusqlite::Result<Changes> {
    let mut out = Changes::default();
    let schema = schema_of(live)?;
    let purging = |plugin: &str| records.begun.iter().any(|(p, _)| p == plugin);
    let (known, held) = (sources(live)?, sources(copy)?);
    let mut unreadable_cluster = false;
    if has_table(copy, "settings")? && has_table(live, "settings")? {
        let (now, then) = (choices(live)?, choices(copy)?);
        // Sources the store holds a choice for (one v0.5.1 knows says
        // nothing of the others), and whether it holds any of the
        // cluster's: the rest of theirs isn't there because it was taken
        // away.
        let mut set = BTreeSet::new();
        let mut clustered = false;
        for key in now.keys() {
            match (owner(key), class_of(key)) {
                (Owner::Source(plugin), Some(Class::Choice { since, .. })) if since > V0_5_1 => {
                    set.insert(plugin);
                }
                (Owner::Cluster, _) => clustered = true,
                _ => {}
            }
        }
        let readable = cluster_reads(&now);
        unreadable_cluster = !readable;
        let cluster_says = clustered || schema >= V0_6_0;
        let keys: BTreeSet<&String> = now.keys().chain(then.keys()).collect();
        for key in keys {
            let Some(Class::Choice { since, unreadable }) = class_of(key) else {
                continue;
            };
            let value = now.get(key).and_then(|v| kept(v, unreadable));
            if !now.contains_key(key) {
                let says = match owner(key) {
                    Owner::Source(plugin) => {
                        set.contains(plugin)
                            || schema >= since
                                && (known.contains_key(plugin) || !held.contains_key(plugin))
                    }
                    Owner::Cluster => cluster_says,
                    // Its rows are gone from a store that issued its id.
                    Owner::Worker(id) => {
                        id.is_none_or(|id| records.next_floor.is_some_and(|next| id < next))
                    }
                    Owner::Other => schema >= since,
                };
                if !says {
                    continue;
                }
            }
            if matches!(owner(key), Owner::Source(plugin) if purging(plugin)) {
                continue;
            }
            let value = match (owner(key), value) {
                (Owner::Cluster, _) if !readable => None,
                (Owner::Cluster, value) if key == NEXT_WORKER_KEY => {
                    next_worker(value, then.get(key), records)
                }
                (Owner::Cluster, Some(value)) => Some(never_undone(key, &value, then.get(key))),
                (Owner::Worker(_), value) if key.starts_with(STANDING) => {
                    purged_still(copy, value, then.get(key))?
                }
                (_, value) => value,
            };
            if value.as_ref() != then.get(key) {
                out.settings.insert(key.clone(), value);
            }
        }
    }
    if out.settings.get(NEXT_WORKER_KEY) == Some(&None) || unreadable_cluster {
        // No cluster in the copy: the next one starts past every id either
        // store issued.
        out.floor = floor(&[live, copy], records)?;
    }
    if has_table(copy, "sources")? {
        out.sources = known
            .into_iter()
            .filter(|(plugin, s)| match held.get(plugin) {
                Some(h) => !purging(plugin) && h.state != s.state,
                None => true,
            })
            .collect();
    }
    Ok(out)
}

/// A worker's standing, by its id.
const STANDING: &str = "workers.standing.";

/// Past every worker id `stores` name, when that's more than the copy's
/// own floor (the last of them).
fn floor(stores: &[&Connection], records: &Records) -> rusqlite::Result<Option<i64>> {
    let mut next = records.next_floor.unwrap_or(0);
    for conn in stores {
        for (key, value) in choices(conn)? {
            let id = match owner(&key) {
                Owner::Worker(id) => id,
                Owner::Cluster if key == NEXT_WORKER_KEY => value
                    .text()
                    .and_then(|t| t.parse::<i64>().ok())
                    .map(|n| n - 1),
                Owner::Cluster if key.starts_with("cluster.cert.") => value
                    .text()
                    .and_then(|t| t.split_ascii_whitespace().nth(1)?.parse().ok()),
                _ => None,
            };
            if let Some(id) = id.filter(|id| (0..i64::from(u32::MAX)).contains(id)) {
                next = next.max(id + 1);
            }
        }
    }
    let own = match stores.last() {
        Some(copy) => super::purges::integer_setting(copy, NEXT_WORKER_FLOOR_KEY)?,
        None => None,
    };
    Ok((next > own.unwrap_or(0)).then_some(next))
}

/// The copy's next worker id: the store's, but never lower than the
/// copy's own or the lowest the store may issue. One that isn't a number
/// is left for the cluster to refuse.
fn next_worker(now: Option<Raw>, then: Option<&Raw>, records: &Records) -> Option<Raw> {
    let number = |v: &Raw| v.text().and_then(|t| t.parse::<i64>().ok());
    let Some(next) = now.as_ref().and_then(number) else {
        return now;
    };
    let next = next
        .max(then.and_then(number).unwrap_or(0))
        .max(records.next_floor.unwrap_or(0));
    Some(Raw::Text(next.to_string().into_bytes()))
}

/// Makes `copy` follow `live`, in one transaction.
pub(super) fn apply(
    copy: &mut Connection,
    live: &Connection,
    records: &Records,
) -> crate::Result<()> {
    let changes = changes(copy, live, records)?;
    if changes.is_empty() {
        return Ok(());
    }
    let tx = crate::begin_write(copy)?;
    for (key, value) in &changes.settings {
        match value {
            Some(value) => tx.execute(
                "INSERT INTO settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT (key) DO UPDATE SET value = excluded.value",
                params![key, value],
            )?,
            None => tx.execute("DELETE FROM settings WHERE key = ?1", [key])?,
        };
    }
    if let Some(floor) = changes.floor {
        super::put_setting(&tx, NEXT_WORKER_FLOOR_KEY, &floor)?;
    }
    for (plugin, s) in &changes.sources {
        let there = tx.execute(
            "UPDATE sources SET state = ?2 WHERE plugin = ?1",
            params![plugin, s.state],
        )?;
        if there == 0 {
            // The next id, as `Store::register_source_as` gives it; with
            // none left the copy's version couldn't register it either.
            tx.execute(
                "INSERT INTO sources (id, plugin, version, state, added_at)
                 SELECT next, ?1, ?2, ?3, ?4
                 FROM (SELECT coalesce(max(id) + 1, 0) AS next FROM sources)
                 WHERE next < ?5",
                params![plugin, s.version, s.state, s.added_at, MAX_SOURCES],
            )?;
        }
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

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};

    use rusqlite::OptionalExtension;
    use rusqlite::types::Value;

    use super::super::{purge_for_restore, purges};
    use super::*;
    use crate::settings_class::tests::samples;
    use crate::sources::SourceSetting;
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
        value(&Connection::open(path).unwrap(), key)
    }

    fn value(conn: &Connection, key: &str) -> Option<Value> {
        conn.query_row("SELECT value FROM settings WHERE key = ?1", [key], |r| {
            r.get(0)
        })
        .optional()
        .unwrap()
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

    /// The copy versions the tests restore: v0.5.1's schema, v0.6.0's,
    /// v0.6.1's and this one.
    fn versions() -> [i64; 4] {
        [V0_5_1, V0_6_0, 27, crate::latest_schema_version()]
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
            (14, true, true, true),
            (15, true, true, false),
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

    /// Follows `live` in a copy on its own, as the restore's last step.
    fn follow(copy: &Path, live: &Connection) {
        let mut copy = Connection::open(copy).unwrap();
        apply(&mut copy, live, &purges::Records::read(live).unwrap()).unwrap();
    }

    /// A copy at `version` with `rows`, unrestored.
    fn copy_at(dir: &Path, version: i64, rows: &[(&str, &str)]) -> PathBuf {
        let path = dir.join("copy.db");
        let _ = std::fs::remove_file(&path);
        let conn = at_version(&path, version);
        rows.iter().for_each(|(k, v)| set(&conn, k, v));
        path
    }

    /// Every key listed as a choice is what it is now, unset included, and
    /// every other is left to the copy (or to the step that carries it).
    #[test]
    fn a_restore_keeps_every_choice_as_it_is_now() {
        let mut s = stores();
        s.live.register_source("nyaa", "1", T).unwrap();
        // The cluster issued worker 1.
        set(s.live.connection(), purges::NEXT_WORKER_FLOOR_KEY, 2);
        let mut choices = 0;
        for (key, class) in samples() {
            // The cluster's follow as one, below.
            if owner(&key) == Owner::Cluster {
                continue;
            }
            let choice = matches!(class, Class::Choice { .. });
            choices += usize::from(choice);
            for version in versions() {
                for (now, then) in [(Some("7"), None), (Some("7"), Some("8")), (None, Some("8"))] {
                    let live = s.live.connection();
                    let before = value(live, &key);
                    match now {
                        Some(now) => set(live, &key, now),
                        None => {
                            live.execute("DELETE FROM settings WHERE key = ?1", [&key])
                                .unwrap();
                        }
                    }
                    let rows: Vec<_> = then.map(|t| (&key[..], t)).into_iter().collect();
                    let copy = copy_at(s.dir.path(), version, &rows);
                    follow(&copy, live);
                    let want = if choice { now } else { then };
                    assert_eq!(
                        get(&copy, &key),
                        want.and_then(text),
                        "{key} v{version} {now:?} {then:?}"
                    );
                    live.execute("DELETE FROM settings WHERE key = ?1", [&key])
                        .unwrap();
                    if let Some(before) = before {
                        set(live, &key, before);
                    }
                }
            }
        }
        assert!(choices > 25, "{choices}");
    }

    /// A store from before a key existed says nothing about it by not
    /// holding it: the copy keeps its own. From the key's schema on, not
    /// holding it means it's unset. A row it does hold (a restore put it
    /// there) is the choice, whatever its schema.
    #[test]
    fn a_store_too_old_to_know_a_key_leaves_the_copys() {
        let dir = tempfile::tempdir().unwrap();
        let latest = crate::latest_schema_version();
        for (key, class) in samples() {
            let Class::Choice { since, .. } = class else {
                continue;
            };
            // A worker's go by its id.
            if key.starts_with("workers.") || key.starts_with("cluster.") {
                continue;
            }
            for (schema, kept) in [(since - 1, true), (since, false)] {
                let live = dir.path().join("live.db");
                let _ = std::fs::remove_file(&live);
                let live = at_version(&live, schema);
                let copy = copy_at(dir.path(), latest, &[(&key, "8")]);
                follow(&copy, &live);
                // A source neither store has registered goes by its rows.
                let want = kept.then(|| Value::Text("8".into()));
                assert_eq!(get(&copy, &key), want, "{key} v{schema}");
                set(&live, &key, "7");
                let copy = copy_at(dir.path(), latest, &[(&key, "8")]);
                follow(&copy, &live);
                assert_eq!(get(&copy, &key), text("7"), "{key} v{schema}");
            }
        }
    }

    /// Back to v0.5.1 and forward again to the copy that rollback kept:
    /// what v0.5.1 doesn't know waited in its store, and what it left out
    /// isn't taken for unset.
    #[test]
    fn choices_wait_in_an_older_version_and_come_forward_again() {
        const NOW: [(&str, &str); 6] = [
            (INTERFACE, "\"wg0\""),
            ("settings.trackers.scrape", "false"),
            ("settings.content.show_adult", "false"),
            ("sources.consent.nyaa", "consent"),
            ("companions.prowlarr.target", "target"),
            ("workers.standing.1", "standing"),
        ];
        let mut s = stores();
        let id = s.live.register_source("nyaa", "1", T).unwrap();
        s.live.set_source_state(id, SourceState::Disabled).unwrap();
        let live = s.live.connection();
        NOW.iter().for_each(|(k, v)| set(live, k, v));
        set(live, purges::NEXT_WORKER_FLOOR_KEY, 2);
        let kept = s.dir.path().join("kept.db");
        live.execute("VACUUM INTO ?1", [kept.to_string_lossy()])
            .unwrap();
        let old = s.restored(V0_5_1, &[("settings.content.show_adult", "true")]);
        let old = Connection::open(old).unwrap();
        for (k, v) in NOW {
            assert_eq!(value(&old, k), text(v), "{k}");
        }
        // Changed there, and one it doesn't know is gone.
        set(&old, "settings.content.show_adult", "true");
        old.execute(
            "DELETE FROM settings WHERE key = 'settings.trackers.scrape'",
            [],
        )
        .unwrap();
        purge_for_restore(&old, &kept, T).unwrap().unwrap();
        for (k, v) in NOW {
            let v = if k.contains("adult") { "true" } else { v };
            assert_eq!(get(&kept, k), text(v), "{k}");
        }
        assert_eq!(states(&kept), [(0, "nyaa".into(), 2)]);
    }

    /// Each source `path` has registered: id, plugin and state.
    fn states(path: &Path) -> Vec<(i64, String, i64)> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT id, plugin, state FROM sources ORDER BY id")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn register(conn: &Connection, id: i64, plugin: &str, state: i64) {
        conn.execute(
            "INSERT INTO sources (id, plugin, version, state, added_at) VALUES (?1, ?2, '1', ?3, 0)",
            params![id, plugin, state],
        )
        .unwrap();
    }

    /// A source is on or off as it is now, whichever id it has in the copy;
    /// one the copy lacks is added, and one only the copy has stays.
    #[test]
    fn a_restore_keeps_each_sources_state() {
        let s = stores();
        let live = s.live.connection();
        for (id, plugin, state) in [(0, "dht", 0), (1, "a", 2), (2, "b", 0), (3, "new", 2)] {
            register(live, id, plugin, state);
        }
        // A state no version knows is off.
        register(live, 4, "odd", 9);
        for version in versions() {
            let copy = copy_at(s.dir.path(), version, &[]);
            let conn = Connection::open(&copy).unwrap();
            for (id, plugin, state) in [(0, "dht", 0), (1, "b", 2), (2, "a", 0), (5, "own", 0)] {
                register(&conn, id, plugin, state);
            }
            drop(conn);
            purge_for_restore(live, &copy, T).unwrap().unwrap();
            let want = [
                (0, "dht", 0),
                (1, "b", 0),
                (2, "a", 2),
                (5, "own", 0),
                (6, "new", 2),
                (7, "odd", 2),
            ];
            let want = want.map(|(id, p, state)| (id, p.to_owned(), state));
            assert_eq!(states(&copy), want, "v{version}");
        }
    }

    /// With no id left for one more, the rest still follows.
    #[test]
    fn a_copy_with_every_source_id_taken_still_follows() {
        let s = stores();
        register(s.live.connection(), 0, "new", 2);
        set(s.live.connection(), INTERFACE, "\"wg0\"");
        let copy = copy_at(s.dir.path(), crate::latest_schema_version(), &[]);
        let conn = Connection::open(&copy).unwrap();
        for id in 0..i64::from(MAX_SOURCES) {
            register(&conn, id, &format!("s{id}"), 0);
        }
        drop(conn);
        follow(&copy, s.live.connection());
        assert_eq!(states(&copy).len(), usize::from(MAX_SOURCES));
        assert_eq!(get(&copy, INTERFACE), text("\"wg0\""));
    }

    /// A purged source stays purged, one switched on again since is on, and
    /// one whose purge had begun is off, with nothing of its own.
    #[test]
    fn a_purged_sources_state_follows_too() {
        const CONSENT: &str = "sources.consent.nyaa";
        for (begun, enabled, want, consent) in [
            (false, false, 3, None),
            (false, true, 0, text("now")),
            (true, false, 2, None),
        ] {
            let mut s = stores();
            let id = s.live.register_source("nyaa", "1", T).unwrap();
            s.live.enable_source(id, Some("before")).unwrap();
            if begun {
                s.live.begin_source_purge(id, T).unwrap();
            } else {
                s.live.finish_source_purge(id, T).unwrap();
            }
            if enabled {
                s.live.enable_source(id, Some("now")).unwrap();
            }
            for version in versions() {
                let copy = copy_at(s.dir.path(), version, &[(CONSENT, "then")]);
                register(&Connection::open(&copy).unwrap(), 0, "nyaa", 0);
                purge_for_restore(s.live.connection(), &copy, T)
                    .unwrap()
                    .unwrap();
                let case = format!("{begun} {enabled} v{version}");
                assert_eq!(states(&copy), [(0, "nyaa".into(), want)], "{case}");
                assert_eq!(get(&copy, CONSENT), consent, "{case}");
            }
        }
    }

    /// Also where the copy doesn't have the source yet.
    #[test]
    fn a_source_being_purged_is_off_in_a_copy_without_it() {
        let mut s = stores();
        let id = s.live.register_source("nyaa", "1", T).unwrap();
        set(s.live.connection(), "sources.config.nyaa", "{}");
        s.live.begin_source_purge(id, T).unwrap();
        for version in versions() {
            let copy = s.restored(version, &[]);
            assert_eq!(states(&copy), [(0, "nyaa".into(), 2)], "v{version}");
            assert_eq!(get(&copy, "sources.config.nyaa"), None, "v{version}");
        }
    }

    const NEXT: &str = "cluster.next_worker";

    /// A cluster's rows, as `lodestar_cluster` writes them: its keys (by
    /// `n`), the next worker id and certificates of workers, revoked or
    /// not.
    fn cluster(n: u8, next: u32, certs: &[(&str, u32, u8)]) -> Vec<(String, String)> {
        let mut rows = vec![
            ("cluster.ca.current".into(), format!("v1 0{n} 0a")),
            ("cluster.server".into(), format!("v1 0{n} 0b 9 0c")),
            (NEXT.into(), next.to_string()),
        ];
        rows.extend(certs.iter().map(|(serial, worker, revoked)| {
            let value = format!("v1 {worker} nas aa bb 9 {revoked}");
            (format!("cluster.cert.{serial}"), value)
        }));
        rows
    }

    fn cluster_in(path: &Path) -> Vec<(String, String)> {
        let conn = Connection::open(path).unwrap();
        let mut stmt = conn
            .prepare("SELECT key, value FROM settings WHERE key LIKE 'cluster.%' ORDER BY key")
            .unwrap();
        stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    fn restored_over(s: &Stores, version: i64, then: &[(String, String)]) -> PathBuf {
        let rows: Vec<_> = then.iter().map(|(k, v)| (&k[..], &v[..])).collect();
        s.restored(version, &rows)
    }

    fn sorted(mut rows: Vec<(String, String)>) -> Vec<(String, String)> {
        rows.sort();
        rows
    }

    /// The cluster's rows follow as one: none of the copy's own stays, but
    /// for what can't be taken back. The next id never goes down.
    #[test]
    fn the_clusters_rows_follow_together() {
        let s = stores();
        let token = |used| format!("v1 aa nas 9 {used} bb");
        let mut now = cluster(1, 4, &[("aa", 1, 1), ("bb", 2, 0), ("cc", 3, 0)]);
        now.push(("cluster.token.11".into(), token(0)));
        for (k, v) in &now {
            set(s.live.connection(), k, v);
        }
        let mut then = cluster(2, 9, &[("aa", 1, 0), ("bb", 2, 1), ("dd", 5, 0)]);
        then.push(("cluster.token.11".into(), token(1)));
        let mut want = cluster(1, 9, &[("aa", 1, 1), ("bb", 2, 1), ("cc", 3, 0)]);
        want.push(("cluster.token.11".into(), token(1)));
        for version in versions() {
            let copy = restored_over(&s, version, &then);
            assert_eq!(cluster_in(&copy), sorted(want.clone()), "v{version}");
            let copy = s.restored(version, &[]);
            assert_eq!(cluster_in(&copy), sorted(now.clone()), "v{version}");
        }
        assert!(unreadable_choices(s.live.connection()).unwrap().is_empty());
    }

    /// The next id is never below the lowest the store may issue either.
    /// v0.5.1 doesn't read `workers.next_floor`, so there it's this row
    /// that says it.
    #[test]
    fn the_next_worker_id_is_past_the_stores_floor() {
        let s = stores();
        for (k, v) in cluster(1, 4, &[]) {
            set(s.live.connection(), &k, v);
        }
        set(s.live.connection(), purges::NEXT_WORKER_FLOOR_KEY, 9);
        for version in versions() {
            for then in [vec![], cluster(1, 3, &[])] {
                let copy = restored_over(&s, version, &then);
                assert_eq!(get(&copy, NEXT), text("9"), "v{version} {then:?}");
            }
        }
    }

    /// With one row that can't be read the copy gets no cluster, and the
    /// next one starts past every id issued. The log names it.
    #[test]
    fn a_cluster_with_a_row_that_cant_be_read_is_left_out() {
        let certs = [("aa", 1, 1), ("bb", 7, 0)];
        for (key, value) in [
            ("cluster.cert.aa", Value::Blob(vec![0])),
            (
                "cluster.cert.aa",
                Value::Text("v1 1 nas aa bb 9 yes".into()),
            ),
            ("cluster.cert.aa", Value::Text("v1 1 nas aa bb 9".into())),
            ("cluster.ca.current", Value::Text("v1 0x 0a".into())),
            ("cluster.server", Value::Text("v2 01 0b 9 0c".into())),
            (NEXT, Value::Text("many".into())),
            (NEXT, Value::Integer(8)),
            (
                "cluster.token.11",
                Value::Text("v1 aa nas 9 0 bb 11".into()),
            ),
            ("cluster.later", Value::Text("v1".into())),
        ] {
            let s = stores();
            let live = s.live.connection();
            for (k, v) in cluster(1, 8, &certs) {
                set(live, &k, v);
            }
            set(live, key, &value);
            let named = unreadable_choices(live).unwrap();
            assert!(named.contains("cluster."), "{key} {value:?}");
            for version in versions() {
                let copy = restored_over(&s, version, &cluster(1, 3, &certs[..1]));
                assert_eq!(cluster_in(&copy), [], "v{version} {key} {value:?}");
                let floor = get(&copy, purges::NEXT_WORKER_FLOOR_KEY);
                assert_eq!(floor, Some(Value::Integer(8)), "v{version} {key} {value:?}");
            }
        }
        // One with a part gone is no cluster either.
        let s = stores();
        for (k, v) in &cluster(1, 8, &certs)[1..] {
            set(s.live.connection(), k, v);
        }
        assert_eq!(cluster_in(&s.restored(26, &[])), []);
    }

    /// A store that never had a cluster has none after a restore either,
    /// and the copy's ids stay taken.
    #[test]
    fn a_cluster_only_the_copy_has_leaves_its_ids_taken() {
        let s = stores();
        let copy = restored_over(&s, crate::latest_schema_version(), &cluster(1, 5, &[]));
        assert_eq!(cluster_in(&copy), []);
        let floor = get(&copy, purges::NEXT_WORKER_FLOOR_KEY);
        assert_eq!(floor, Some(Value::Integer(5)));
    }

    /// A purge is for good: a worker purged in either store is purged.
    #[test]
    fn a_worker_purged_in_the_copy_stays_purged() {
        const KEY: &str = "workers.standing.1";
        let row = |at: &str, why: &str, purged: &str| {
            format!("{{\"v\":1,\"quarantined_at\":{at},\"reason\":{why},\"purged_at\":{purged}}}")
        };
        let (held, purged) = (row("5", "\"admin\"", "null"), row("null", "null", "7"));
        let both = row("5", "\"admin\"", "7");
        for (now, then, want) in [
            (None, &purged, Some(&purged)),
            (Some(&held), &purged, Some(&both)),
            (Some(&purged), &held, Some(&purged)),
            // Released since: the store's.
            (None, &held, None),
        ] {
            let s = stores();
            let live = s.live.connection();
            set(live, purges::NEXT_WORKER_FLOOR_KEY, 2);
            if let Some(now) = now {
                set(live, KEY, now);
            }
            for version in versions() {
                let copy = s.restored(version, &[(KEY, then)]);
                let got = get(&copy, KEY);
                assert_eq!(got, want.and_then(|w| text(w)), "{now:?} {then}");
            }
        }
    }

    /// Rows the restore reads for itself that can't be read stop nothing.
    #[test]
    fn a_row_the_restore_reads_can_be_odd() {
        let keys = [
            crate::LISTS_GEN_KEY,
            crate::LISTS_EPOCH_KEY,
            crate::PACK_SCAN_GEN_KEY,
            crate::rules::CLASS_GEN,
            purges::NEXT_WORKER_FLOOR_KEY,
            "floor.pending:list:1",
            "sources.purging.nyaa",
            "sources.purged.nyaa",
            "workers.purged.1",
            "filter.packs.applied",
        ];
        for value in ["7", "x'ff'", "'x'", "CAST(x'ff' AS TEXT)", "9.5"] {
            let s = stores();
            let live = s.live.connection();
            live.execute(
                "INSERT INTO subscriptions (id, url, name, kind, action, interval_secs)
                 VALUES (1, 'https://list.example/a', 'a', 0, 0, 60)",
                [],
            )
            .unwrap();
            for key in keys {
                live.execute(
                    &format!(
                        "INSERT INTO settings (key, value) VALUES ('{key}', {value})
                         ON CONFLICT (key) DO UPDATE SET value = excluded.value"
                    ),
                    [],
                )
                .unwrap();
            }
            for version in versions() {
                s.restored(version, &[]);
            }
        }
    }

    /// What v0.5.1 knows of a source says nothing of what it doesn't.
    #[test]
    fn a_key_an_old_store_knows_doesnt_unset_one_it_doesnt() {
        let dir = tempfile::tempdir().unwrap();
        let live = at_version(&dir.path().join("live.db"), V0_5_1);
        register(&live, 0, "dht", 0);
        set(&live, "sources.priority.dht", "\"low\"");
        let rows = [
            ("sources.agents.dht", "3"),
            ("sources.priority.dht", "\"high\""),
        ];
        let copy = restored(dir.path(), &live, V0_6_0, &rows);
        assert_eq!(get(&copy, "sources.agents.dht"), text("3"));
        assert_eq!(get(&copy, "sources.priority.dht"), text("\"low\""));
    }

    /// A worker's rows are the store's for every id it issued, and the
    /// copy's own for the others.
    #[test]
    fn a_workers_rows_go_by_whether_the_store_issued_its_id() {
        let s = stores();
        let live = s.live.connection();
        set(live, "workers.standing.1", "now");
        for (floor, second) in [(None, text("then")), (Some(3), None)] {
            if let Some(floor) = floor {
                set(live, purges::NEXT_WORKER_FLOOR_KEY, floor);
            }
            for version in versions() {
                let copy = s.restored(
                    version,
                    &[
                        ("workers.standing.1", "then"),
                        ("workers.standing.2", "then"),
                        ("workers.prefs.3", "then"),
                        ("workers.label.x", "then"),
                    ],
                );
                let case = format!("{floor:?} v{version}");
                assert_eq!(get(&copy, "workers.standing.1"), text("now"), "{case}");
                assert_eq!(get(&copy, "workers.standing.2"), second, "{case}");
                assert_eq!(get(&copy, "workers.prefs.3"), text("then"), "{case}");
                assert_eq!(get(&copy, "workers.label.x"), None, "{case}");
            }
        }
    }

    /// A value that isn't text never stops the restore. The copy gets what
    /// the key says instead, and the key is named.
    #[test]
    fn a_choice_that_cant_be_read_is_treated_the_safe_way() {
        let odd = || [Value::Integer(7), Value::Blob(vec![0, 159])];
        for (key, class) in samples() {
            let Class::Choice { unreadable, .. } = class else {
                continue;
            };
            if owner(&key) == Owner::Cluster {
                continue;
            }
            for raw in odd() {
                let s = stores();
                let live = s.live.connection();
                set(live, &key, &raw);
                set(live, "settings.content.show_adult", "false");
                let copy = s.restored(crate::latest_schema_version(), &[(&key, "then")]);
                let want = match unreadable {
                    Unreadable::Nothing => None,
                    Unreadable::AsItIs => Some(raw.clone()),
                    Unreadable::NoRoute => text(""),
                };
                assert_eq!(get(&copy, &key), want, "{key}");
                assert_eq!(get(&copy, "settings.content.show_adult"), text("false"));
                let named = unreadable_choices(live).unwrap();
                let entry = listed(&key).unwrap().0;
                let want = (unreadable != Unreadable::AsItIs).then_some(entry);
                assert!(named.iter().eq(&want), "{key}: {named:?}");
            }
        }
    }

    /// Text that isn't UTF-8, in a value or a key, stops nothing either.
    #[test]
    fn text_that_isnt_utf8_doesnt_stop_a_restore() {
        let s = stores();
        let live = s.live.connection();
        live.execute_batch(
            "INSERT INTO settings (key, value) VALUES
                 ('settings.content.show_adult', CAST(x'22ff22' AS TEXT)),
                 ('filter.packs.review', CAST(x'22ff22' AS TEXT));
             INSERT INTO settings (key, value) VALUES (CAST(x'73ff' AS TEXT), 'x');",
        )
        .unwrap();
        for version in versions() {
            let copy = s.restored(version, &[("settings.content.show_adult", "true")]);
            assert_eq!(get(&copy, "settings.content.show_adult"), None);
        }
        let named = unreadable_choices(live).unwrap();
        assert!(named.iter().eq(&["settings.content."]), "{named:?}");
    }

    /// The store at any schema a migration can have left it at is followed,
    /// with a migration's unfinished writes beside it.
    #[test]
    fn a_store_at_any_schema_is_followed() {
        let dir = tempfile::tempdir().unwrap();
        let latest = crate::latest_schema_version();
        for schema in 1..=latest {
            let live = at_version(&dir.path().join(format!("live-v{schema}.db")), schema);
            set(&live, INTERFACE, "\"wg0\"");
            let mode: String = live
                .query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))
                .unwrap();
            assert_eq!(mode, "wal");
            let half = Connection::open(live.path().unwrap()).unwrap();
            crate::pair_key::ensure_registered(&half).unwrap();
            half.execute_batch("BEGIN IMMEDIATE").unwrap();
            set(&half, INTERFACE, "\"half\"");
            for (_, sql) in (crate::schema::MIGRATIONS.iter()).filter(|(v, _)| *v == schema + 1) {
                half.execute_batch(sql).unwrap();
            }
            for version in [V0_5_1, latest] {
                let copy = copy_at(dir.path(), version, &[(INTERFACE, "\"tun9\"")]);
                assert!(purge_for_restore(&live, &copy, T).unwrap().is_some());
                assert_eq!(
                    get(&copy, INTERFACE),
                    text("\"wg0\""),
                    "v{schema} v{version}"
                );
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
