//! The one step every update rollback runs on the snapshot it restores,
//! before the snapshot is hashed and renamed over the store: [`scrub`].
//! Each path calls it from the code that hashes the snapshot, so no path
//! can rename one that wasn't scrubbed:
//!
//! - Unix: the rollback journal's choice of snapshot (`journal`), which
//!   the probation rollback and a manual Roll back both take;
//! - Windows, portable build: the rollback's choice in `windows::portable`;
//! - Windows, MSI: the update helper has the service run it under its
//!   own account (`windows::rollback`, `windows::service::scrub_start`),
//!   never as SYSTEM.
//!
//! The scrub is `lodestar rollback`'s: [`snapshots::purge_for_restore`]
//! against the live store, read-only. The restored store keeps every
//! deletion, hold and purge the store it replaces recorded. A scrub that
//! fails refuses the snapshot: the caller keeps the live store.

use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

use lodestar_store::open::{Access, open_file};
use lodestar_store::rusqlite::{Connection, OptionalExtension};
use lodestar_store::snapshots;

use super::log_events::ROLLBACK_CHOICE_UNREADABLE;
use crate::cli::util;

/// What a restore does to the settings ([`snapshots::purge_for_restore`]),
/// as every command that asks before one says it.
pub const SETTINGS: &str = "Alerts, collections, marks on torrents and API keys added since then \
     are lost too. Your settings, sources, connected apps, companions, workers and filter rules \
     stay as they are now. Child-safety rules you switched off since come back on.";
/// What to do before going back to a version without the VPN interface
/// setting.
pub const KILL_SWITCH: &str = "If you use a VPN, turn on its kill switch first.";

/// What a version before 0.6.0 does with the settings added since.
pub const NEWER_SETTINGS: &str =
    "doesn't know some newer settings; they apply again when you update.";

/// What going back to `version` means for the VPN interface and the other
/// settings it lacks, to follow other text: empty for 0.6.0, the first
/// release with the interface, and later, and for `image` (this build,
/// which has it).
pub fn no_interface(version: &str) -> String {
    match super::layout::parse_version(version) {
        Some(v) if (v.major, v.minor) < (0, 6) => {
            format!(
                " Version {v} can't limit crawling to a VPN interface: it uses any route. \
                 {KILL_SWITCH} It also {NEWER_SETTINGS}"
            )
        }
        _ => String::new(),
    }
}

/// Scrubs `snapshot` in place against the live store at `live_db`, so it
/// can be restored over it. `now` is the clock the purge's expiries use.
///
/// In order: the live store must be a regular file (without it there is
/// nothing to carry, so nothing is restored); the snapshot's hot-column
/// stamp is cleared, since the purge changes its torrents; the purge runs
/// and the snapshot is fsynced. Its modification time is put back either
/// way, so a scrub that's previewed or refused doesn't move its expiry
/// (a refused one may still have had its stamp cleared, which only means
/// a rebuild if it's ever restored).
///
/// A copy without hold tables is refused when the live store has them:
/// the holds couldn't be carried into it.
pub fn scrub(live_db: &Path, snapshot: &Path, now: i64) -> Result<(), String> {
    if !fs::symlink_metadata(live_db).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "the store {} isn't there to check the snapshot against",
            live_db.display()
        ));
    }
    if !fs::symlink_metadata(snapshot).is_ok_and(|m| m.is_file()) {
        return Err(format!("{} isn't a regular file", snapshot.display()));
    }
    let modified = fs::metadata(snapshot).and_then(|m| m.modified()).ok();
    let result = scrub_inner(live_db, snapshot, now);
    let kept = modified.map_or(Ok(()), |at| set_modified(snapshot, at));
    result?;
    kept.map_err(|e| {
        format!(
            "putting back the modification time of {}: {e}",
            snapshot.display()
        )
    })
}

/// Logs each kind of choice in the store being replaced that the restored
/// one doesn't have, as it couldn't be read. Best effort: the restore is
/// done.
pub fn log_unreadable_choices(live: &Connection) {
    for setting in snapshots::unreadable_choices(live).unwrap_or_default() {
        lodestar_log::log_event!(ROLLBACK_CHOICE_UNREADABLE, setting = setting);
    }
}

fn scrub_inner(live_db: &Path, snapshot: &Path, now: i64) -> Result<(), String> {
    let live = util::open_read_only(live_db).map_err(|e| e.to_string())?;
    {
        let copy = open_file(snapshot, Access::ReadWrite, Duration::ZERO)
            .map_err(|e| format!("opening {}: {e}", snapshot.display()))?;
        let holds = |c: &Connection| has_table(c, "cs_hashes");
        if holds(&live)? && !holds(&copy)? {
            return Err(format!(
                "{} is too old to keep the store's holds",
                snapshot.display()
            ));
        }
        lodestar_pipeline::invalidate_hot(&copy)
            .map_err(|e| format!("marking the hot-column snapshot stale: {e}"))?;
        copy.close()
            .map_err(|(_, e)| format!("closing {}: {e}", snapshot.display()))?;
    }
    match snapshots::purge_for_restore(&live, snapshot, now) {
        Ok(Some(_)) => log_unreadable_choices(&live),
        Ok(None) => {
            return Err(format!(
                "this version can't remove deleted torrents from {}",
                snapshot.display()
            ));
        }
        Err(e) => {
            return Err(format!(
                "removing deleted torrents from {}: {e}",
                snapshot.display()
            ));
        }
    }
    super::layout::options()
        .write(true)
        .open(snapshot)
        .and_then(|f| f.sync_all())
        .map_err(|e| format!("syncing {}: {e}", snapshot.display()))
}

fn has_table(conn: &Connection, name: &str) -> Result<bool, String> {
    conn.query_row(
        "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = ?1",
        [name],
        |_| Ok(()),
    )
    .optional()
    .map(|r| r.is_some())
    .map_err(|e| e.to_string())
}

fn set_modified(path: &Path, at: SystemTime) -> std::io::Result<()> {
    super::layout::options()
        .write(true)
        .open(path)?
        .set_modified(at)
}

/// What the tests of every rollback path check: the live store's
/// deletions and holds, read before the rollback, are all in the store
/// it restores.
#[cfg(test)]
pub(crate) mod fixture {
    use std::collections::BTreeSet;
    use std::path::Path;

    use lodestar_store::Store;
    use lodestar_store::rusqlite::{Connection, params};

    /// Torrents both stores hold before the live store changes.
    const SHARED: [[u8; 20]; 2] = [[0xa1; 20], [0xa2; 20]];

    /// Adds [`SHARED`]'s torrents to a store file, as they were before
    /// the snapshot was taken.
    pub fn seed(db: &Path) {
        let conn = Connection::open(db).unwrap();
        for (i, h) in SHARED.iter().enumerate() {
            conn.execute(
                "INSERT INTO torrents (id, info_hash, name, size, piece_len, piece_count,
                     file_count, info_size, flags, discovered_at, metadata_at, last_seen_at)
                 VALUES (?1, ?2, ?3, 0, 0, 0, 0, 0, 0, 0, 0, 0)",
                params![1000 + i as i64, &h[..], format!("shared {i}")],
            )
            .unwrap();
        }
        // A core rule switched off when the snapshot was taken.
        conn.execute(
            "INSERT INTO core_membership (rule, enabled) VALUES ('CS-5', 0)
             ON CONFLICT (rule) DO UPDATE SET enabled = 0",
            [],
        )
        .unwrap();
    }

    /// The live store's changes since the snapshot: a deletion and one of
    /// each kind of hold, at `now`.
    pub fn change_live(db: &Path, now: i64) {
        let mut store = Store::open(db, lodestar_store::StoreConfig::default()).unwrap();
        store.delete_torrents(&SHARED[..1]).unwrap();
        store.add_cs_hashes(&[[0xb1; 20]], 0, now).unwrap();
        store.add_cs_hashes(&[[0xb2; 20]], 1, now).unwrap();
        store.add_cs_sig(0x5eed, now).unwrap();
        store.set_core_switch("CS-5", true).unwrap();
        let c = store.connection();
        c.execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'CS-3', ?2)",
            params![&[0xb3u8; 20][..], now],
        )
        .unwrap();
        c.execute(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
             VALUES (?1, 'CS-2a', NULL, ?2, ?3)",
            params![&[0xb4u8; 20][..], now, now + 30 * 86_400],
        )
        .unwrap();
        c.execute(
            "INSERT INTO subscriptions (url, name, kind, action, floor, interval_secs)
             VALUES ('https://list.example/floor', 'floor', 0, 4, 1, 3600)",
            [],
        )
        .unwrap();
    }

    /// Saves a source that signs in with an account at `db`: `on`, with
    /// its key, or off, with its key removed. Its consent stays.
    pub fn save_account_source(db: &Path, on: bool) {
        let mut store = Store::open(db, lodestar_store::StoreConfig::default()).unwrap();
        let id = store.register_source("prowlarr", "1", 1).unwrap();
        if on {
            store
                .set_settings_text(&[
                    ("sources.consent.prowlarr", "consent"),
                    ("sources.secret.prowlarr/api_key", "key"),
                ])
                .unwrap();
        } else {
            store
                .update_settings_text(
                    &[("sources.consent.prowlarr", "consent")],
                    &["sources.secret.prowlarr/api_key"],
                )
                .unwrap();
        }
        store
            .connection()
            .execute(
                "UPDATE sources SET state = ?2 WHERE id = ?1",
                params![id.get(), if on { 0 } else { 2 }],
            )
            .unwrap();
    }

    /// The source is on with its key, or off without one, and still is
    /// once a start has registered it.
    pub fn assert_account_source(db: &Path, on: bool) {
        let mut store = Store::open(db, lodestar_store::StoreConfig::default()).unwrap();
        let state = if on {
            lodestar_store::SourceState::Enabled
        } else {
            lodestar_store::SourceState::Disabled
        };
        store.register_source("prowlarr", "2", 2).unwrap();
        let rows = store.sources().unwrap();
        let row = rows.iter().find(|r| r.plugin == "prowlarr").unwrap();
        assert_eq!(row.state, state);
        let text = |key| store.setting_text(key).unwrap();
        assert_eq!(
            text("sources.secret.prowlarr/api_key").as_deref(),
            on.then_some("key")
        );
        assert_eq!(text("sources.consent.prowlarr").as_deref(), Some("consent"));
    }

    /// The live store's deletions and holds.
    #[derive(Debug)]
    pub struct Holds {
        deleted: BTreeSet<Vec<u8>>,
        cs_hashes: Vec<(Vec<u8>, i64)>,
        cs_sigs: BTreeSet<i64>,
        tombstones: BTreeSet<Vec<u8>>,
        quarantine: BTreeSet<Vec<u8>>,
        off: BTreeSet<String>,
        floor_lists: BTreeSet<String>,
    }

    fn set<T: Ord + lodestar_store::rusqlite::types::FromSql>(
        c: &Connection,
        sql: &str,
    ) -> BTreeSet<T> {
        let mut stmt = c.prepare(sql).unwrap();
        stmt.query_map([], |r| r.get(0))
            .unwrap()
            .map(Result::unwrap)
            .collect()
    }

    impl Holds {
        /// Read before the rollback, at `now`; never empty, so the check
        /// can't pass on nothing.
        pub fn read(db: &Path, now: i64) -> Holds {
            let c = Connection::open(db).unwrap();
            let mut stmt = c.prepare("SELECT hash, origin FROM cs_hashes").unwrap();
            let cs_hashes = stmt
                .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            drop(stmt);
            let holds = Holds {
                deleted: set(&c, "SELECT hash FROM snapshot_deletions"),
                cs_hashes,
                cs_sigs: set(&c, "SELECT sig FROM cs_sigs"),
                tombstones: set(&c, "SELECT hash FROM tombstones"),
                quarantine: set(
                    &c,
                    &format!("SELECT hash FROM quarantine WHERE expires_at > {now}"),
                ),
                off: set(&c, "SELECT rule FROM core_membership WHERE enabled = 0"),
                floor_lists: set(&c, "SELECT url FROM subscriptions WHERE floor = 1"),
            };
            assert!(
                !holds.deleted.is_empty()
                    && !holds.cs_hashes.is_empty()
                    && !holds.cs_sigs.is_empty()
                    && !holds.tombstones.is_empty()
                    && !holds.quarantine.is_empty()
                    && !holds.floor_lists.is_empty(),
                "{holds:?}"
            );
            holds
        }

        /// Every deletion and hold is in the store at `db`: no deleted
        /// hash is stored, every hold is there (a hash as strong or
        /// stronger), and no core rule is off that the live store has on.
        pub fn assert_in(&self, db: &Path) {
            let c = Connection::open(db).unwrap();
            let stored: BTreeSet<Vec<u8>> = set(&c, "SELECT info_hash FROM torrents");
            assert!(
                self.deleted.is_disjoint(&stored),
                "a deleted torrent is stored"
            );
            for (hash, origin) in &self.cs_hashes {
                let got: Option<i64> = c
                    .query_row(
                        "SELECT origin FROM cs_hashes WHERE hash = ?1",
                        [hash],
                        |r| r.get(0),
                    )
                    .ok();
                assert!(
                    got.is_some_and(|g| g <= *origin),
                    "a floor entry is missing"
                );
            }
            assert!(self.cs_sigs.is_subset(&set(&c, "SELECT sig FROM cs_sigs")));
            let tombstones: BTreeSet<Vec<u8>> = set(&c, "SELECT hash FROM tombstones");
            assert!(self.tombstones.is_subset(&tombstones));
            let held: BTreeSet<Vec<u8>> = set(&c, "SELECT hash FROM quarantine");
            assert!(
                self.quarantine
                    .iter()
                    .all(|h| held.contains(h) || tombstones.contains(h))
            );
            let off: BTreeSet<String> =
                set(&c, "SELECT rule FROM core_membership WHERE enabled = 0");
            assert!(
                off.is_subset(&self.off),
                "a core rule the live store has on is off"
            );
            assert!(
                self.floor_lists
                    .is_subset(&set(&c, "SELECT url FROM subscriptions WHERE floor = 1"))
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fixture::{Holds, change_live, seed};
    use super::*;
    use lodestar_store::{Store, StoreConfig};

    const NOW: i64 = 1_900_000_000;

    struct Setup {
        _dir: tempfile::TempDir,
        live: std::path::PathBuf,
        snap: std::path::PathBuf,
    }

    /// A live store and a snapshot taken from it before it changed.
    fn setup() -> Setup {
        let dir = tempfile::tempdir().unwrap();
        let live = dir.path().join("lodestar.db");
        let latest = lodestar_store::latest_schema_version();
        let snap = dir.path().join(format!("lodestar.pre-v{}.db", latest + 1));
        drop(Store::open(&live, StoreConfig::default()).unwrap());
        seed(&live);
        let conn = Connection::open(&live).unwrap();
        conn.execute("VACUUM INTO ?1", [snap.to_str().unwrap()])
            .unwrap();
        drop(conn);
        change_live(&live, NOW);
        Setup {
            _dir: dir,
            live,
            snap,
        }
    }

    fn back_dated(path: &Path) -> SystemTime {
        let at = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_800_000_000);
        set_modified(path, at).unwrap();
        at
    }

    #[test]
    fn the_scrubbed_snapshot_keeps_every_deletion_and_hold() {
        let s = setup();
        let holds = Holds::read(&s.live, NOW);
        let live_before = fs::read(&s.live).unwrap();
        let at = back_dated(&s.snap);
        scrub(&s.live, &s.snap, NOW).unwrap();
        holds.assert_in(&s.snap);
        // Only the snapshot is written; its time stays.
        assert_eq!(fs::read(&s.live).unwrap(), live_before);
        assert_eq!(fs::metadata(&s.snap).unwrap().modified().unwrap(), at);
        let c = Connection::open(&s.snap).unwrap();
        util::quick_check(&c).unwrap();
        // Scrubbing again changes nothing it holds.
        drop(c);
        scrub(&s.live, &s.snap, NOW).unwrap();
        holds.assert_in(&s.snap);
    }

    /// A source's route comes with a login that opens with the keys the
    /// install has now, whichever keys the snapshot's was sealed with.
    #[test]
    fn a_kept_proxy_login_opens_with_the_keys_the_install_has_now() {
        use lodestar_integrations::{Secret, SecretStore};
        use lodestar_sources::consent::{SOCKS5_PASSWORD, SOCKS5_USERNAME, SourceCredentials};
        use std::sync::{Arc, Mutex};

        let s = setup();
        let data = s.live.parent().unwrap();
        let open = |db: &Path| {
            let store = Store::open(db, StoreConfig::default()).unwrap();
            Arc::new(Mutex::new(store))
        };
        let save = |db: &Path, login: &str| {
            let store = open(db);
            let keys = SourceCredentials::new(store.clone(), data.to_path_buf());
            let seal = |name| {
                let value = Secret::new(format!("{login} {name}"));
                keys.seal("bitmagnet", name, &value).unwrap()
            };
            let (user, pass) = (seal(SOCKS5_USERNAME), seal(SOCKS5_PASSWORD));
            let login = [(SOCKS5_USERNAME, &user[..]), (SOCKS5_PASSWORD, &pass[..])];
            let route = Some("socks5 10.8.0.1 1080 proxy");
            let mut store = store.lock().unwrap();
            store
                .set_plugin_egress("bitmagnet", route, &login, &[])
                .unwrap();
        };
        save(&s.snap, "earlier");
        let mut keys = SecretStore::open_or_create(data).unwrap();
        let first = keys.primary_key_id();
        assert_ne!(keys.rotate().unwrap(), first);
        save(&s.live, "current");
        assert_eq!(keys.retire_old_keys().unwrap(), 1);

        scrub(&s.live, &s.snap, NOW).unwrap();
        let login = SourceCredentials::new(open(&s.snap), data.to_path_buf())
            .socks5_now("bitmagnet")
            .unwrap()
            .expect("a login");
        assert_eq!(
            login.username.expose(),
            format!("current {SOCKS5_USERNAME}")
        );
        assert_eq!(
            login.password.expose(),
            format!("current {SOCKS5_PASSWORD}")
        );
    }

    /// Each companion's own route is kept, under the key the companions'
    /// code reads.
    #[test]
    fn a_companions_route_stays_as_it_is_now() {
        use lodestar_companions::inputs::CompanionId;

        let s = setup();
        let keys: Vec<String> = ["prowlarr", "qbittorrent", "flaresolverr"]
            .iter()
            .map(|id| crate::companions::egress_key(&CompanionId::parse(id).unwrap()))
            .collect();
        let row = |db: &Path, key: &str| {
            let store = Store::open(db, StoreConfig::default()).unwrap();
            store.setting_text(key).unwrap()
        };
        let route = "socks5 10.8.0.1 1080 proxy";
        for (db, value) in [(&s.live, route), (&s.snap, "direct")] {
            let mut store = Store::open(db, StoreConfig::default()).unwrap();
            for key in &keys {
                store.set_settings_text(&[(key, value)]).unwrap();
            }
        }
        scrub(&s.live, &s.snap, NOW).unwrap();
        for key in &keys {
            assert_eq!(row(&s.snap, key).as_deref(), Some(route), "{key}");
        }
    }

    /// What a restore keeps is read by the restored version as any saved
    /// value is: an interface it refuses stops its start, and a source's
    /// route it can't read is down.
    #[test]
    fn a_kept_value_is_read_like_any_saved_one() {
        use lodestar_pipeline::control::{EgressSetting, saved_settings};

        for (interface, refused) in [("\"a/ b:\"", true), ("7", true), ("\"wg0\"", false)] {
            // Windows takes names Linux refuses.
            let interface = if cfg!(windows) && interface == "\"a/ b:\"" {
                "\" wg0\""
            } else {
                interface
            };
            let s = setup();
            let mut live = Store::open(&s.live, StoreConfig::default()).unwrap();
            live.set_settings_text(&[
                ("settings.crawler.interface", interface),
                ("sources.egress.bitmagnet", "tunnel 10.8.0.1"),
                ("sources.egress.nyaa", "socks5 10.8.0.1 1080 proxy"),
            ])
            .unwrap();
            drop(live);
            scrub(&s.live, &s.snap, NOW).unwrap();
            let store = Store::open(&s.snap, StoreConfig::default()).unwrap();
            let config = crate::config::Config::default();
            let started = crate::settings::with_saved_crawler(&config, &store).unwrap();
            let got = started.dht.crawl_interface();
            assert_eq!(got.is_err(), refused, "{interface}: {got:?}");
            assert!(!matches!(got, Ok(None)), "{interface}: unset");
            let route = |plugin| saved_settings(&store, plugin, false).unwrap().egress;
            assert!(route("bitmagnet").is_err(), "down");
            assert!(matches!(route("nyaa"), Ok(EgressSetting::Socks5(_))));
        }
    }

    /// Settings no version reads, a row of every kind, don't stop the
    /// restore an update that failed runs, nor the start after it.
    #[test]
    fn settings_that_cant_be_read_stop_neither_the_restore_nor_the_start() {
        use lodestar_pipeline::control::saved_settings;
        use std::sync::{Arc, Mutex};

        let s = setup();
        let keys = [
            "settings.content.show_adult",
            "settings.logging.data",
            "settings.network.http_bind",
            "settings.network#revision",
            "webhooks.sonarr.token_sha256",
            "integrations.listener.8080",
            "sources.consent.nyaa",
            "sources.egress.nyaa",
            "sources.schedule.nyaa",
            "workers.prefs.1",
            "companions.prowlarr.target",
        ];
        for db in [&s.live, &s.snap] {
            let mut store = Store::open(db, StoreConfig::default()).unwrap();
            let rows = keys.map(|k| (k, &[0xff, 0x00][..]));
            store.update_settings_raw(&rows, &[]).unwrap();
        }
        scrub(&s.live, &s.snap, NOW).unwrap();
        let store = Store::open(&s.snap, StoreConfig::default()).unwrap();
        for key in keys {
            let want = (key == "sources.egress.nyaa").then(String::new);
            assert_eq!(store.setting_text(key).unwrap(), want, "{key}");
        }
        assert!(
            saved_settings(&store, "nyaa", false)
                .unwrap()
                .egress
                .is_err()
        );
        let config = crate::config::Config {
            data_dir: s.live.parent().unwrap().to_path_buf(),
            ..crate::config::Config::default()
        };
        crate::settings::Registry::load(&config, Arc::new(Mutex::new(store))).unwrap();
    }

    /// A worker quarantined or purged since the snapshot is refused in the
    /// restored store, and one released since isn't.
    #[test]
    fn a_workers_standing_stays_as_it_is_now() {
        use crate::cluster::quarantine::{Reason, Standing};
        use lodestar_cluster::WorkerId;
        use lodestar_pipeline::remote::Standing as _;

        let s = setup();
        let open = |db: &Path| Store::open(db, StoreConfig::default()).unwrap();
        let seeded = |store: &Store| {
            let standing = Standing::default();
            standing.seed_from(store).unwrap();
            standing
        };
        let mut snap = open(&s.snap);
        let standing = seeded(&snap);
        standing
            .quarantine(&mut snap, WorkerId(3), Reason::Admin, NOW)
            .unwrap();
        drop(snap);
        let mut live = open(&s.live);
        // The ids up to 3 are issued.
        live.set_settings_text(&[("cluster.next_worker", "4")])
            .unwrap();
        let standing = seeded(&live);
        standing
            .quarantine(&mut live, WorkerId(1), Reason::ReverifyFailed, NOW)
            .unwrap();
        standing.purge(&mut live, WorkerId(2), NOW).unwrap();
        drop(live);
        scrub(&s.live, &s.snap, NOW).unwrap();
        let standing = seeded(&open(&s.snap));
        assert!(standing.get(WorkerId(1)).quarantined());
        assert_eq!(standing.last_purge(WorkerId(2)), Some(NOW));
        assert!(standing.refuses_late(WorkerId(2)));
        assert!(!standing.get(WorkerId(3)).refused());
    }

    /// A live store that can't be read refuses the restore, says which
    /// file, and leaves both as they were.
    #[test]
    fn an_unreadable_live_store_refuses_the_restore() {
        let s = setup();
        for side in util::side_files(&s.live) {
            let _ = fs::remove_file(side);
        }
        fs::write(&s.live, b"not a database".repeat(600)).unwrap();
        let (live, snap) = (fs::read(&s.live).unwrap(), fs::read(&s.snap).unwrap());
        let e = scrub(&s.live, &s.snap, NOW).unwrap_err();
        assert!(e.contains("lodestar.db"), "{e}");
        assert_eq!(fs::read(&s.live).unwrap(), live);
        assert_eq!(fs::read(&s.snap).unwrap(), snap);
    }

    #[test]
    fn only_a_version_without_the_interface_setting_is_said_to_lack_it() {
        for version in ["0.5.0", "0.5.1", "0.5.2-rc.1"] {
            let want = format!(
                " Version {version} can't limit crawling to a VPN interface: it uses any route. \
                 If you use a VPN, turn on its kill switch first. It also doesn't know some newer \
                 settings; they apply again when you update."
            );
            assert_eq!(no_interface(version), want);
        }
        for version in ["0.6.0-rc.1", "0.6.0", "0.10.0", "1.0.0", "image", ""] {
            assert_eq!(no_interface(version), "", "{version}");
        }
    }

    #[test]
    fn without_the_live_store_the_snapshot_is_refused() {
        let s = setup();
        fs::remove_file(&s.live).unwrap();
        for side in util::side_files(&s.live) {
            let _ = fs::remove_file(side);
        }
        let before = fs::read(&s.snap).unwrap();
        assert!(scrub(&s.live, &s.snap, NOW).is_err());
        assert_eq!(fs::read(&s.snap).unwrap(), before);
    }

    #[test]
    fn a_failed_purge_refuses_it_and_leaves_the_live_store() {
        let s = setup();
        let live_before = fs::read(&s.live).unwrap();
        // A copy at a schema this build can't purge.
        let c = Connection::open(&s.snap).unwrap();
        c.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (9999, 0)",
            [],
        )
        .unwrap();
        drop(c);
        let at = back_dated(&s.snap);
        assert!(scrub(&s.live, &s.snap, NOW).is_err());
        assert_eq!(fs::read(&s.live).unwrap(), live_before);
        assert_eq!(fs::metadata(&s.snap).unwrap().modified().unwrap(), at);
        // Not a database at all.
        fs::write(&s.snap, b"not a database").unwrap();
        assert!(scrub(&s.live, &s.snap, NOW).is_err());
        assert_eq!(fs::read(&s.live).unwrap(), live_before);
    }

    #[test]
    fn a_copy_without_hold_tables_is_refused() {
        let s = setup();
        fs::remove_file(&s.snap).unwrap();
        let c = Connection::open(&s.snap).unwrap();
        c.execute_batch(
            "CREATE TABLE schema_migrations (version INTEGER PRIMARY KEY, applied_at INTEGER);
             INSERT INTO schema_migrations VALUES (3, 0);
             CREATE TABLE settings (key TEXT PRIMARY KEY, value);",
        )
        .unwrap();
        drop(c);
        // Not V3's own schema either, so it's refused as it opens.
        let err = scrub(&s.live, &s.snap, NOW).unwrap_err();
        assert!(err.contains("too old") || err.contains("schema"), "{err}");
    }

    #[test]
    fn a_snapshot_that_isnt_a_regular_file_is_refused() {
        let s = setup();
        let dir = s.snap.with_extension("d");
        fs::create_dir(&dir).unwrap();
        assert!(scrub(&s.live, &dir, NOW).is_err());
    }
}
