//! A source purge reaches every record that names the source: the index's
//! log, attribution, Insights' counts and import records,
//! and its preview counts what it does.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::import::repair;
use lodestar_store::unverified::{PurgeCursor, PurgePreview, PurgeStep};
use lodestar_store::{
    Prepared, PreparedTorrent, RepairCodes, RepairOptions, SearchableCodes, SourceId, SourceState,
    Store, StoreConfig, WriteBatch, flags,
};
use rusqlite::params;

const T: i64 = 1_700_000_000;
const STORED: i64 = 4;
const OPTS: RepairOptions = RepairOptions {
    codes: RepairCodes {
        searchable: SearchableCodes {
            stage: 5,
            newly: 10,
            delay: 11,
        },
        stored_stage: 4,
        stored: STORED as u32,
    },
    since_hour: 0,
    recount_imported: true,
};

fn info_bytes(name: &str) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5)),
        (b"name".to_vec(), b(name.as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    to_vec(&OwnedValue::Dict(e.into_iter().collect()))
}

fn prepared(store: &Store, name: &str) -> Prepared {
    store
        .preparer()
        .prepare(&Info::parse(&info_bytes(name)).unwrap(), None)
        .unwrap()
}

/// Stores a torrent through the writer, found by `source`; its id.
fn store_torrent(store: &mut Store, p: &Prepared, source: SourceId) -> i64 {
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: p,
                discovered_at: T + 10,
                metadata_at: T + 10,
                extra_flags: 0,
                source,
                verified: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap()
        .prepared[0]
        .id()
}

fn count(store: &Store, sql: &str) -> i64 {
    store.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

fn exec(store: &Store, sql: &str, p: impl rusqlite::Params) {
    store.connection().execute(sql, p).unwrap();
}

fn purge_all(store: &mut Store, source: SourceId, limit: usize) -> PurgeStep {
    let mut total = PurgeStep::default();
    let mut cursor = PurgeCursor::START;
    loop {
        let s = store.purge_source(source, cursor, limit).unwrap();
        total.unverified_deleted += s.unverified_deleted;
        total.unverified_kept += s.unverified_kept;
        total.claims_deleted += s.claims_deleted;
        total.candidates_deleted += s.candidates_deleted;
        total.candidates_stripped += s.candidates_stripped;
        total.memberships_deleted += s.memberships_deleted;
        total.imports_cleared += s.imports_cleared;
        total.back_to_fetch += s.back_to_fetch;
        total.stored_moved += s.stored_moved;
        total.stored_added += s.stored_added;
        total.rollups_deleted += s.rollups_deleted;
        total.torrents_deleted.extend(&s.torrents_deleted);
        total.torrents_kept += s.torrents_kept;
        total.firsts_moved += s.firsts_moved;
        total.cohorts_deleted += s.cohorts_deleted;
        total.state_deleted += s.state_deleted;
        total.queue_deleted += s.queue_deleted;
        total.rederive |= s.rederive;
        match s.next {
            Some(c) => cursor = c,
            None => return total,
        }
    }
}

fn as_preview(t: &PurgeStep) -> PurgePreview {
    PurgePreview {
        unverified_deleted: t.unverified_deleted as u64,
        unverified_kept: t.unverified_kept as u64,
        claims_deleted: t.claims_deleted as u64,
        candidates_deleted: t.candidates_deleted as u64,
        candidates_stripped: t.candidates_stripped as u64,
        memberships_deleted: t.memberships_deleted as u64,
        imports_cleared: t.imports_cleared as u64,
        back_to_fetch: t.back_to_fetch as u64,
        stored_moved: t.stored_moved as u64,
        stored_added: t.stored_added as u64,
        rollups_deleted: t.rollups_deleted as u64,
        torrents_deleted: t.torrents_deleted.len() as u64,
        torrents_kept: t.torrents_kept as u64,
        firsts_moved: t.firsts_moved as u64,
        cohorts_deleted: t.cohorts_deleted as u64,
        state_deleted: t.state_deleted as u64,
        queue_deleted: t.queue_deleted as u64,
    }
}

/// An import source with `adapter`, and one finished job of it; the job id.
fn import_job(store: &Store, id: i64, adapter: &str) -> i64 {
    exec(
        store,
        "INSERT INTO import_sources (id, adapter, dataset, schema_sig) VALUES (?1, ?2, zeroblob(?1), x'01')",
        params![id, adapter],
    );
    exec(
        store,
        "INSERT INTO import_jobs (id, source, adapter_ver, contract_ver, phase, control, options,
             created_at, updated_at) VALUES (?1, ?1, 1, 1, 5, 0, x'', ?2, ?2)",
        params![id, T],
    );
    id
}

/// `id` as `job` imported it: a member, marked imported, with a quality
/// row whose verification is `verification` (2 is verified), public.
fn imported(store: &Store, id: i64, job: i64, verification: i64) {
    imported_as(store, id, job, verification, 1);
}

/// [`imported`], with quality privacy `privacy` (2 is private, mirrored
/// in the row's flags as an import mirrors it).
fn imported_as(store: &Store, id: i64, job: i64, verification: i64, privacy: i64) {
    exec(
        store,
        "INSERT INTO import_membership (torrent_id, job, created) VALUES (?1, ?2, 0)",
        params![id, job],
    );
    exec(
        store,
        "INSERT OR REPLACE INTO import_quality (torrent_id, completeness, verification, privacy,
             repair, source_at, imported_at) VALUES (?1, 2, ?2, ?3, 0, NULL, ?4)",
        params![id, verification, privacy, T],
    );
    if privacy == 2 {
        exec(
            store,
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            params![id, flags::PRIVATE],
        );
    }
    // Counted once, when it's first marked.
    exec(
        store,
        "UPDATE insights_state SET value = value + 1 WHERE key = 'imported'
         AND (SELECT flags & ?2 FROM torrents WHERE id = ?1) = 0",
        params![id, flags::IMPORTED],
    );
    exec(
        store,
        "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
        params![id, flags::IMPORTED],
    );
}

fn bit(s: SourceId) -> i64 {
    1 << s.get()
}

/// The store a purge of `nyaa` is checked on, with every kind of record
/// that names it. Returns `(store, dht, nyaa, prowlarr, ids)`.
struct Scene {
    store: Store,
    dht: SourceId,
    nyaa: SourceId,
    prowlarr: SourceId,
    /// Only Nyaa found it.
    alone: i64,
    /// Nyaa first, then the DHT.
    shared: i64,
    /// Nyaa's import alone vouched for its info; the DHT found it too.
    unvouched: i64,
    /// Nyaa's import, verified; the DHT found it too.
    vouched: i64,
    /// Nyaa's and Prowlarr's imports both hold it.
    both: i64,
    /// Nyaa's private import alone vouched for its info; the DHT found it
    /// too.
    private: i64,
}

fn scene() -> Scene {
    scene_in(Store::open_in_memory(StoreConfig::default()).unwrap())
}

fn scene_in(mut store: Store) -> Scene {
    let dht = store.register_source("dht", "1", T).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let prowlarr = store.register_source("prowlarr", "1", T).unwrap();
    exec(
        &store,
        "INSERT OR REPLACE INTO index_watermark_hour (hour, last_id) VALUES (1, 1000000)",
        [],
    );
    let mut stored = |name: &str, first: SourceId, then: Option<SourceId>| {
        let p = prepared(&store, name);
        let id = store_torrent(&mut store, &p, first);
        if let Some(s) = then {
            store_torrent(&mut store, &p, s);
        }
        id
    };
    let alone = stored("alone", nyaa, None);
    let shared = stored("shared", nyaa, Some(dht));
    let unvouched = stored("unvouched", nyaa, Some(dht));
    let vouched = stored("vouched", dht, Some(nyaa));
    let both = stored("both", prowlarr, Some(nyaa));
    let private = stored("private", nyaa, Some(dht));
    let twice = stored("twice", dht, Some(nyaa));
    let unnamed = stored("unnamed", dht, Some(nyaa));
    let nyaa_job = import_job(&store, 1, "nyaa");
    let prowlarr_job = import_job(&store, 2, "prowlarr");
    imported(&store, unvouched, nyaa_job, 1);
    imported(&store, vouched, nyaa_job, 2);
    imported(&store, both, nyaa_job, 1);
    imported(&store, both, prowlarr_job, 1);
    imported(&store, alone, nyaa_job, 1);
    imported_as(&store, private, nyaa_job, 1, 2);
    // Held by two of Nyaa's jobs; and one with no first source.
    let second_job = import_job(&store, 3, "nyaa");
    imported(&store, twice, nyaa_job, 2);
    imported(&store, twice, second_job, 2);
    imported(&store, unnamed, nyaa_job, 2);
    exec(
        &store,
        "UPDATE torrents SET first_source = NULL WHERE id = ?1",
        [unnamed],
    );
    // What enrichment derived from the import's text.
    exec(
        &store,
        "UPDATE torrents SET content_type = 1, junk_score = 3, group_key = 9, comp = x'01'
         WHERE id = ?1",
        [unvouched],
    );
    for table in [
        "torrent_parsed (torrent_id, parser_ver, data)",
        "torrent_extra (torrent_id, data)",
        "torrent_raw (torrent_id, data)",
    ] {
        let values = if table.contains("parser_ver") {
            "(?1, 1, x'00')"
        } else {
            "(?1, x'00')"
        };
        exec(
            &store,
            &format!("INSERT OR REPLACE INTO {table} VALUES {values}"),
            [unvouched],
        );
    }
    for (i, job) in [(1u8, nyaa_job), (2, nyaa_job), (3, prowlarr_job)] {
        exec(
            &store,
            "INSERT INTO import_candidates (hash, job, name, size, missing, privacy, at)
             VALUES (?1, ?2, x'6e616d65', 5, 1, ?3, ?4)",
            params![&[0xc0 | i; 20][..], job, i64::from(i == 2) * 2, T],
        );
    }
    // Your own record of a torrent its import vouched for alone.
    exec(
        &store,
        "INSERT INTO user_items (torrent_id, favourite, hidden, labels, note, created_at,
             updated_at) VALUES (?1, 1, 0, NULL, 'mine', ?2, ?2)",
        params![unvouched, T],
    );
    for s in [dht, nyaa, prowlarr] {
        exec(
            &store,
            "INSERT INTO cohort_hour (cohort, source, stage, reason, count) VALUES (?1, ?2, 1, 0, 3)",
            params![T / 3600, s.get()],
        );
        exec(
            &store,
            "INSERT INTO cohort_day (day, source, stage, reason, count) VALUES (?1, ?2, 1, 0, 3)",
            params![T / 86_400 - 40, s.get()],
        );
    }
    // What each source harvested, rediscovered and dropped, by hour and
    // by a compacted day.
    for s in [dht, nyaa, prowlarr] {
        for metric in 1..=3 {
            exec(
                &store,
                "INSERT INTO rollup_hour (hour, metric, dim, key, value) VALUES (?1, ?2, ?3, 0, 5)",
                params![T / 3600, metric, s.get()],
            );
            exec(
                &store,
                "INSERT INTO rollup_day (day, metric, dim, key, value) VALUES (?1, ?2, ?3, 1, 5)",
                params![T / 86_400 - 40, metric, s.get()],
            );
        }
    }
    // Insights' counts as a repair counts them.
    store.repair_rollups(OPTS).unwrap();
    store.set_source_state(nyaa, SourceState::Disabled).unwrap();
    Scene {
        store,
        dht,
        nyaa,
        prowlarr,
        alone,
        shared,
        unvouched,
        vouched,
        both,
        private,
    }
}

#[test]
fn a_purge_leaves_the_source_nowhere() {
    let Scene {
        mut store,
        dht,
        nyaa,
        prowlarr,
        alone,
        shared,
        unvouched,
        vouched,
        both,
        private,
    } = scene();
    exec(&store, "DELETE FROM reindex_log", []);
    let before = store.class_gen().unwrap();
    let total = purge_all(&mut store, nyaa, 2);
    // What was derived from the import's text is derived again.
    assert!(total.rederive);
    assert!(store.class_gen().unwrap() > before);

    let row = |id: i64| -> (String, i64, i64, Option<u8>) {
        store
            .connection()
            .query_row(
                "SELECT name, flags, sources, first_source FROM torrents WHERE id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .unwrap()
    };
    let named = |table: &str, col: &str| {
        count(
            &store,
            &format!("SELECT count(*) FROM {table} WHERE {col} = {}", nyaa.get()),
        )
    };
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM torrents WHERE id = {alone}")
        ),
        0
    );
    // No torrent carries its bit or names it first.
    assert_eq!(
        count(
            &store,
            &format!(
                "SELECT count(*) FROM torrents WHERE sources & {} != 0",
                bit(nyaa)
            )
        ),
        0
    );
    assert_eq!(named("torrents", "first_source"), 0);
    assert_eq!(row(shared).3, Some(dht.get()));
    assert_eq!(row(both).3, Some(prowlarr.get()));
    // Every kept torrent is logged, so the index writes it again.
    for id in [shared, unvouched, vouched, both, private] {
        let logged = count(
            &store,
            &format!("SELECT count(*) FROM reindex_log WHERE torrent_id = {id}"),
        );
        assert!(logged > 0, "{id}");
    }
    // Insights: no cohort or newly-stored count names it.
    assert_eq!(named("cohort_hour", "source"), 0);
    assert_eq!(named("cohort_day", "source"), 0);
    for table in ["rollup_hour", "rollup_day"] {
        let by = |dim: u8| {
            count(
                &store,
                &format!(
                    "SELECT count(*) FROM {table} WHERE metric BETWEEN 1 AND {STORED} AND dim = {dim}"
                ),
            )
        };
        assert_eq!(by(nyaa.get()), 0, "{table}");
        assert!(by(prowlarr.get()) > 0, "{table}: another source's stay");
    }
    assert_eq!(
        count(
            &store,
            &format!(
                "SELECT count(*) FROM cohort_day WHERE source = {}",
                dht.get()
            )
        ),
        1,
        "another source's cohorts stay"
    );
    // Imports: of its jobs' candidates, only the private one is left,
    // by hash and privacy; none of its memberships.
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM import_candidates WHERE job = 1"
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM import_candidates WHERE job = 1 AND privacy = 2
             AND name IS NULL AND size IS NULL"
        ),
        1
    );
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM import_candidates WHERE job = 2"
        ),
        1,
        "Prowlarr's stays"
    );
    assert_eq!(
        count(
            &store,
            "SELECT count(*) FROM import_membership WHERE job = 1"
        ),
        0
    );
    // What Prowlarr's import holds keeps its marks, name and file list.
    assert_eq!(row(both).0, "both");
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM torrent_files WHERE torrent_id = {both}")
        ),
        1
    );
    assert_ne!(row(both).1 & flags::IMPORTED, 0);
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM import_quality WHERE torrent_id = {both}")
        ),
        1
    );
    // A verified import's info stays; its marks go.
    let (name, fl, _, _) = row(vouched);
    assert_eq!(name, "vouched");
    assert_eq!(fl & (flags::IMPORTED | flags::FILES_PARTIAL), 0);
    // What its import alone vouched for stays an import whose info is
    // unknown, without the import's text or what was derived from it.
    for id in [unvouched, private] {
        let (name, fl, _, _) = row(id);
        let hash: Vec<u8> = store
            .connection()
            .query_row("SELECT info_hash FROM torrents WHERE id = ?1", [id], |r| {
                r.get(0)
            })
            .unwrap();
        let hex: String = hash.iter().map(|b| format!("{b:02x}")).collect();
        assert_eq!(name, hex, "{id}");
        assert_ne!(fl & flags::IMPORTED, 0, "{id}");
        assert_ne!(fl & flags::FILES_PARTIAL, 0, "{id}");
        let (completeness, verification): (i64, i64) = store
            .connection()
            .query_row(
                "SELECT completeness, verification FROM import_quality WHERE torrent_id = ?1",
                [id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(
            (completeness, verification),
            (1, 0),
            "partial, unknown: {id}"
        );
        for table in [
            "torrent_files",
            "torrent_parsed",
            "torrent_extra",
            "torrent_raw",
        ] {
            assert_eq!(
                count(
                    &store,
                    &format!("SELECT count(*) FROM {table} WHERE torrent_id = {id}")
                ),
                0,
                "{table} {id}"
            );
        }
        assert_eq!(
            count(
                &store,
                &format!(
                    "SELECT count(*) FROM torrents WHERE id = {id} AND content_type IS NULL
                     AND junk_score IS NULL AND group_key IS NULL AND comp IS NULL AND file_count = 0"
                )
            ),
            1,
            "{id}"
        );
    }
    assert!(store.is_wanted(unvouched).unwrap().is_some());
    assert!(store.is_wanted(vouched).unwrap().is_none());
    // A private one stays private, and is never fetched.
    assert_ne!(row(private).1 & flags::PRIVATE, 0);
    assert_eq!(
        count(
            &store,
            &format!("SELECT privacy FROM import_quality WHERE torrent_id = {private}")
        ),
        2
    );
    assert!(store.is_wanted(private).unwrap().is_none());
    // Yours stays.
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM user_items WHERE torrent_id = {unvouched}")
        ),
        1
    );
    // A repair finds nothing to raise in the newly-stored counts or the
    // imported total.
    let r = store.repair_rollups(OPTS).unwrap();
    assert_eq!((r.hours_stored, r.imported), (0, None), "{r:?}");
}

#[test]
fn the_preview_counts_what_the_purge_does() {
    for limit in [1, 3, 5, 7] {
        let Scene {
            mut store, nyaa, ..
        } = scene();
        let preview = store.purge_preview(nyaa).unwrap();
        assert_eq!(
            preview,
            as_preview(&purge_all(&mut store, nyaa, limit)),
            "{limit}"
        );
    }
    let Scene {
        mut store, nyaa, ..
    } = scene();
    let preview = store.purge_preview(nyaa).unwrap();
    assert_ne!(preview, PurgePreview::default());
    let total = purge_all(&mut store, nyaa, 2);
    assert_eq!(preview, as_preview(&total));
    for (what, n) in [
        ("candidates", total.candidates_deleted),
        ("stripped", total.candidates_stripped),
        ("memberships", total.memberships_deleted),
        ("cleared", total.imports_cleared),
        ("to fetch", total.back_to_fetch),
        ("moved", total.stored_moved),
        ("added", total.stored_added),
        ("firsts", total.firsts_moved),
        ("cohorts", total.cohorts_deleted),
    ] {
        assert!(n > 0, "{what}");
    }
    assert_eq!(store.purge_preview(nyaa).unwrap(), PurgePreview::default());
}

/// Its late results are among the counts the preview names and the purge
/// deletes, by hour and by day. Another source's stay.
#[test]
fn late_results_are_previewed_and_deleted() {
    let Scene {
        mut store,
        dht,
        nyaa,
        ..
    } = scene();
    let without = store.purge_preview(nyaa).unwrap().rollups_deleted;
    for (table, at) in [("rollup_hour", "hour"), ("rollup_day", "day")] {
        for source in [dht, nyaa] {
            exec(
                &store,
                &format!(
                    "INSERT INTO {table} ({at}, metric, dim, key, value) VALUES (3, 16, ?1, 0, 2)"
                ),
                [source.get()],
            );
        }
    }
    let preview = store.purge_preview(nyaa).unwrap();
    assert_eq!(preview.rollups_deleted, without + 2);
    assert_eq!(preview, as_preview(&purge_all(&mut store, nyaa, 2)));
    for table in ["rollup_hour", "rollup_day"] {
        let of = |s: SourceId| {
            let sql = format!(
                "SELECT count(*) FROM {table} WHERE metric = 16 AND dim = {}",
                s.get()
            );
            count(&store, &sql)
        };
        assert_eq!((of(dht), of(nyaa)), (1, 0), "{table}");
    }
}

#[test]
fn a_row_back_to_fetching_takes_its_fetched_info_in_place() {
    let Scene {
        mut store,
        dht,
        nyaa,
        unvouched,
        vouched,
        shared,
        ..
    } = scene();
    purge_all(&mut store, nyaa, 2);
    let batch = store.wanted_between(0, 1_000).unwrap();
    let ids: Vec<i64> = batch.rows.iter().map(|(id, _)| *id).collect();
    assert!(ids.contains(&unvouched), "{ids:?}");
    assert!(!ids.contains(&vouched) && !ids.contains(&shared), "{ids:?}");
    // Its info, fetched from the swarm.
    let p = prepared(&store, "unvouched");
    assert_eq!(store_torrent(&mut store, &p, dht), unvouched);
    let (name, fl): (String, i64) = store
        .connection()
        .query_row(
            "SELECT name, flags FROM torrents WHERE id = ?1",
            [unvouched],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(name, "unvouched");
    assert_eq!(fl & (flags::IMPORTED | flags::FILES_PARTIAL), 0);
    assert_eq!(
        count(
            &store,
            &format!("SELECT count(*) FROM torrent_files WHERE torrent_id = {unvouched}")
        ),
        1
    );
    assert!(store.is_wanted(unvouched).unwrap().is_none());
    assert_eq!(left_behind(&store, unvouched), 0);
    // A plain network row, out of Insights' imported total.
    let r = store.repair_rollups(OPTS).unwrap();
    assert_eq!((r.hours_stored, r.imported), (0, None), "{r:?}");
}

#[test]
fn purged_import_names_leave_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let Scene {
        mut store, nyaa, ..
    } = scene_in(Store::open(&db, StoreConfig::default()).unwrap());
    let marker = "purge-import-marker-8c2e";
    exec(
        &store,
        "UPDATE import_candidates SET name = ?1 WHERE job = 1",
        [marker.as_bytes()],
    );
    purge_all(&mut store, nyaa, 100);
    // Read with the store open: the scrub, not the close, takes it out
    // of the WAL.
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "{}: secure_delete zeroes the name",
            path.display()
        );
    }
    drop(store);
}

/// Its quality row's `repair::LEFT_BEHIND` bit, or 0.
fn left_behind(store: &Store, id: i64) -> i64 {
    count(
        store,
        &format!(
            "SELECT coalesce((SELECT repair & {} FROM import_quality WHERE torrent_id = {id}), 0)",
            repair::LEFT_BEHIND
        ),
    )
}

/// A remote worker's record of `p`, committed as a worker's is.
fn remote_record(store: &mut Store, p: &Prepared, source: SourceId) {
    store
        .write(&WriteBatch {
            prepared: &[PreparedTorrent {
                torrent: p,
                discovered_at: T + 20,
                metadata_at: T + 20,
                extra_flags: flags::REMOTE_UNVERIFIED,
                source,
                verified: true,
            }],
            prepared_by: &[7],
            ..WriteBatch::default()
        })
        .unwrap();
}

#[test]
fn a_workers_record_leaves_a_row_marked_until_a_fetch_here() {
    let Scene {
        mut store,
        dht,
        nyaa,
        unvouched,
        ..
    } = scene();
    purge_all(&mut store, nyaa, 2);
    assert_ne!(left_behind(&store, unvouched), 0);
    let p = prepared(&store, "unvouched");
    remote_record(&mut store, &p, dht);
    let fl = store.torrent(unvouched).unwrap().unwrap().flags;
    assert_ne!(fl & flags::IMPORTED, 0, "a worker's word keeps the mark");
    assert_ne!(left_behind(&store, unvouched), 0);
    store_torrent(&mut store, &p, dht);
    let fl = store.torrent(unvouched).unwrap().unwrap().flags;
    assert_eq!(fl & (flags::IMPORTED | flags::REMOTE_UNVERIFIED), 0);
    assert_eq!(left_behind(&store, unvouched), 0);
}

#[test]
fn an_import_no_job_holds_keeps_its_mark_through_a_fetch() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", T).unwrap();
    let p = prepared(&store, "legacy");
    let id = store_torrent(&mut store, &p, dht);
    // A legacy import: marked, partial, with no job and no quality row.
    exec(
        &store,
        "UPDATE torrents SET flags = flags | ?2, info_size = 0 WHERE id = ?1",
        params![id, flags::IMPORTED | flags::FILES_PARTIAL],
    );
    store_torrent(&mut store, &p, dht);
    let fl = store.torrent(id).unwrap().unwrap().flags;
    assert_eq!(fl & flags::FILES_PARTIAL, 0, "upgraded");
    assert_ne!(fl & flags::IMPORTED, 0, "its provenance stays");
}

/// Its newly-stored counts in compacted days: each hour's row folded into
/// its day's, and the hours below the next day compacted.
fn compact_stored(store: &Store) {
    exec(
        store,
        "INSERT INTO rollup_day (day, metric, dim, key, value)
         SELECT hour / 24, metric, dim, key, sum(value) FROM rollup_hour WHERE metric = ?1
         GROUP BY hour / 24, metric, dim, key
         ON CONFLICT DO UPDATE SET value = value + excluded.value",
        [STORED],
    );
    exec(store, "DELETE FROM rollup_hour WHERE metric = ?1", [STORED]);
    exec(
        store,
        "UPDATE insights_state SET value = ?1 WHERE key = 'compacted_before_day'",
        [T / 86_400 + 2],
    );
}

/// Newly-stored counts under `dim`, in compacted days.
fn stored_days(store: &Store, dim: u8) -> i64 {
    count(
        store,
        &format!(
            "SELECT coalesce(sum(value), 0) FROM rollup_day WHERE metric = {STORED} AND dim = {dim}"
        ),
    )
}

#[test]
fn compacted_days_take_the_same_counts() {
    for limit in [1, 2] {
        let Scene {
            mut store,
            dht,
            nyaa,
            ..
        } = scene();
        compact_stored(&store);
        let before = stored_days(&store, dht.get());
        let preview = store.purge_preview(nyaa).unwrap();
        let total = purge_all(&mut store, nyaa, limit);
        assert_eq!(preview, as_preview(&total), "{limit}");
        assert!(
            total.stored_moved > 0 && total.stored_added > 0,
            "{total:?}"
        );
        assert_eq!(stored_days(&store, nyaa.get()), 0);
        assert_eq!(
            stored_days(&store, dht.get()),
            before + (total.stored_moved + total.stored_added) as i64,
            "moved and added under the dht, in days"
        );
        assert_eq!(
            count(
                &store,
                &format!("SELECT count(*) FROM rollup_hour WHERE metric = {STORED}")
            ),
            0
        );
    }
}

#[test]
fn a_private_candidates_name_leaves_the_database_file() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let Scene {
        mut store, nyaa, ..
    } = scene_in(Store::open(&db, StoreConfig::default()).unwrap());
    // Only the private candidate is left to its job, so its strip is a
    // step of its own.
    exec(
        &store,
        "DELETE FROM import_candidates WHERE job = 1 AND privacy != 2",
        [],
    );
    exec(&store, "DELETE FROM import_membership WHERE job = 1", []);
    let marker = "private-candidate-marker-5d1a";
    exec(
        &store,
        "UPDATE import_candidates SET name = ?1 WHERE job = 1",
        [marker.as_bytes()],
    );
    store
        .connection()
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
        .unwrap();
    let total = purge_all(&mut store, nyaa, 1);
    assert_eq!(total.candidates_stripped, 1);
    for entry in std::fs::read_dir(dir.path()).unwrap() {
        let path = entry.unwrap().path();
        let bytes = std::fs::read(&path).unwrap();
        assert!(
            !bytes.windows(marker.len()).any(|w| w == marker.as_bytes()),
            "{}: secure_delete zeroes the name",
            path.display()
        );
    }
    drop(store);
}

#[test]
fn a_first_source_moves_to_one_that_remains() {
    let Scene {
        mut store,
        dht,
        nyaa,
        ..
    } = scene();
    let p = prepared(&store, "named elsewhere");
    let id = store_torrent(&mut store, &p, dht);
    exec(
        &store,
        "UPDATE torrents SET first_source = ?2 WHERE id = ?1",
        params![id, nyaa.get()],
    );
    // Its counts as a repair counts them, under the purged source.
    store.repair_rollups(OPTS).unwrap();
    let preview = store.purge_preview(nyaa).unwrap();
    let total = purge_all(&mut store, nyaa, 2);
    assert_eq!(preview, as_preview(&total));
    let first: Option<u8> = store
        .connection()
        .query_row(
            "SELECT first_source FROM torrents WHERE id = ?1",
            [id],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(first, Some(dht.get()));
    let r = store.repair_rollups(OPTS).unwrap();
    assert_eq!(r.hours_stored, 0, "{r:?}");
    assert_eq!(
        count(
            &store,
            &format!(
                "SELECT count(*) FROM rollup_hour WHERE metric = {STORED} AND dim = {}",
                nyaa.get()
            )
        ),
        0
    );
}
