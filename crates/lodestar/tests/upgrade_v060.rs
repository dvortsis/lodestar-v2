//! The update a 0.6.0 user's first start of this version makes, in the
//! real binary, from a data folder the released 0.6.0 binary wrote
//! (`fixtures/v060`, whose README says how it was made).
//!
//! - One start migrates the store after a snapshot of it, judges every
//!   stored torrent by this build's filter core, and keeps the search
//!   index unless this build's index version is a newer one.
//! - `lodestar rollback` with this build puts 0.6.0's store back with
//!   every torrent, and the update can then be made again.

use std::path::Path;

mod common;
mod ports;
mod session;
mod upgrade;

use upgrade::*;

const V060: Fixture = Fixture {
    dir: "v060",
    sums_sha256: "db4c279125c5a8046f1af81ed9f059d0288007a8281957e578b8923778e51405",
    schema: 26,
    password: "v051 fixture password",
};

/// 0.6.0's search index.
const V060_INDEX: &str = "v9-t2";

/// One start on `data` to a finished update, then a clean stop: whether
/// it rebuilt the index.
fn update(data: &Path) -> bool {
    let db = data.join("lodestar.db");
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = V060.login(port);
    if notice_required(port, &cookie) {
        accept_notice(port, &cookie);
    }
    wait_found(&mut server, port, &cookie, "fixture", &ALL);
    wait_judged(&mut server, &db);
    // An index of a newer version replaces 0.6.0's when it's ready.
    let newer = lodestar_search::IndexVersion::CURRENT.dir_name() != V060_INDEX;
    if newer && data.join("index").join(V060_INDEX).exists() {
        server.wait_for("the swap to the rebuilt index", |log| {
            log.contains("search.swapped").then_some(())
        });
    }
    check_queries(&mut server, port, &cookie);
    let rebuilt = server.drain().contains("search.rebuild_started");
    server.stop();
    assert_eq!(schema_of(&db), lodestar_store::latest_schema_version());
    rebuilt
}

#[test]
fn a_v060_data_folder_updates_and_its_torrents_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    V060.copy(data);
    let db = data.join("lodestar.db");
    let before = stored(&db);
    assert_eq!(before.0, sorted(&ALL));
    // 0.6.0's filter core judged them, not this build's.
    assert!(!every_verdict_is_current(&db));

    let same_index = lodestar_search::IndexVersion::CURRENT.dir_name() == V060_INDEX;
    assert_eq!(update(data), !same_index, "an index rebuild");
    assert_eq!(stored(&db), before);

    // 0.6.0's store was kept as the snapshot before the first migration.
    let first = lodestar_store::snapshots::list(&db)
        .unwrap()
        .into_iter()
        .find(|s| {
            matches!(
                s.kind,
                lodestar_store::snapshots::Kind::PreMigration { version, .. }
                    if version == V060.schema + 1
            )
        })
        .expect("a snapshot before the first migration");
    assert_eq!(schema_of(&first.path), V060.schema);
    assert_eq!(stored(&first.path), before);

    // The next start has nothing left to do.
    assert!(!update(data), "a second index rebuild");
}

/// As the release notes say to go back. 0.6.0 itself isn't run here: the
/// store it finds is at its own schema with every torrent and its own
/// keys, and no index of this build is where it would read it.
#[test]
fn a_rollback_puts_the_v060_store_back_and_it_updates_again() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    V060.copy(data);
    let db = data.join("lodestar.db");
    let before = stored(&db);
    let seal_key = std::fs::read(data.join("seal.key")).unwrap();
    update(data);

    let snapshot = format!("lodestar.pre-v{}.db", V060.schema + 1);
    let listed = rollback(data, &[]);
    assert!(listed.contains(&snapshot), "{listed}");
    let restored = rollback(data, &[&snapshot, "--yes"]);
    assert!(
        restored.contains(&format!("schema v{}", V060.schema)),
        "{restored}"
    );
    assert_eq!(schema_of(&db), V060.schema);
    assert_eq!(stored(&db), before);
    assert!(
        std::fs::read(data.join("seal.key")).unwrap() == seal_key,
        "seal.key changed"
    );
    assert!(
        !data.join("index").exists(),
        "this build's index is still in place"
    );
    let kept = lodestar_store::snapshots::list(&db)
        .unwrap()
        .into_iter()
        .find(|s| matches!(s.kind, lodestar_store::snapshots::Kind::BeforeRollback))
        .expect("the store before the rollback is kept");
    assert_eq!(
        schema_of(&kept.path),
        lodestar_store::latest_schema_version()
    );

    update(data);
    assert_eq!(stored(&db), before);
}

/// While 0.6.0's torrents wait to be judged by this build's core, every
/// one of them is served: a newer core doesn't hide the library. The
/// server's own pass over so few is too short to search during, so this
/// reads the store with the pass still due, by the condition every search
/// and listing serves a torrent by.
#[test]
fn a_v060_library_stays_served_until_it_is_judged_again() {
    let dir = tempfile::tempdir().unwrap();
    V060.copy(dir.path());
    let db = dir.path().join("lodestar.db");
    let mut store =
        lodestar_store::Store::open(&db, lodestar_store::StoreConfig::default()).unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some(),
        "nothing waits to be judged"
    );
    let served: i64 = store
        .connection()
        .query_row(
            &format!(
                "SELECT count(*) FROM torrents t WHERE {}",
                lodestar_store::CORE_GATE_SQL
            ),
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(served, ALL.len() as i64);
}
