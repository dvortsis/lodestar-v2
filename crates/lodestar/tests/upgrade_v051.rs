//! The upgrade a v0.5.1 user's first start of this version makes, in the
//! real binary, from a data folder the released v0.5.1 binary wrote
//! (`fixtures/v051`, whose README says how it was made and checked).
//!
//! - One start migrates the store from v0.5.1's schema (12) to this
//!   build's, after a snapshot of it, and rebuilds the search index from
//!   the store while v0.5.1's index serves; the fixture's torrents are
//!   then found by name and by filters.
//! - After it, the store records a current verdict for every stored torrent.
//! - `lodestar rollback` with this build puts v0.5.1's store back with
//!   every torrent, and the upgrade can then be made again.
//! - A damaged store is refused: the start fails by itself with exit
//!   status 1, never panics or serves, and leaves the store as it was.
//!
//! The per-migration tests stay with the store crate. Every
//! wait is for a condition, with a deadline.

use std::io::Write;
use std::path::Path;

mod common;
mod ports;
mod session;
mod upgrade;

use upgrade::*;

const V051: Fixture = Fixture {
    dir: "v051",
    sums_sha256: "1ff19a04261811de273e24e46026f76a2bb1b666c576893273575b3210377cab",
    schema: 12,
    password: "v051 fixture password",
};

#[test]
fn a_v051_data_folder_upgrades_and_its_torrents_are_found() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    V051.copy(data);
    let db = data.join("lodestar.db");
    // The fixture isn't marked as judged by this build's core.
    assert!(!every_verdict_is_current(&db));

    // The first start of this build: the migration, then the index
    // rebuild while v0.5.1's index serves.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    // The account v0.5.1's setup made still signs in. v0.5.1 accepted
    // notice 3, so the newer one is asked for first, as for any user
    // after a notice change.
    let cookie = V051.login(port);
    assert!(notice_required(port, &cookie));
    accept_notice(port, &cookie);
    assert!(!notice_required(port, &cookie));
    wait_found(
        &mut server,
        port,
        &cookie,
        "quokka",
        &[QUOKKA_1080, QUOKKA_720],
    );
    server.wait_for("the swap to the rebuilt index", |log| {
        log.contains("search.swapped").then_some(())
    });
    check_queries(&mut server, port, &cookie);
    // After the swap the server deletes v0.5.1's index, retrying while
    // the files are still in use (Windows can't delete a file that's
    // still mapped), so it can outlast the queries: wait for it to go
    // before stopping the server, or the stop can leave it behind. If
    // the cleanup gives up (`search.cleanup_left`), fail at once and say
    // so rather than wait out the deadline.
    let old_index = data.join("index").join("v5-t1");
    let deleted = server.wait_for("v0.5.1's index to be deleted", |log| {
        if !old_index.exists() {
            Some(true)
        } else {
            log.contains("search.cleanup_left").then_some(false)
        }
    });
    assert!(
        deleted,
        "the cleanup gave up on v0.5.1's index:\n{}",
        server.drain()
    );
    wait_judged(&mut server, &db);
    server.stop();

    // That one start did the whole upgrade: the store is at this build's
    // schema, and v0.5.1's store was kept as the snapshot before it.
    assert_eq!(schema_of(&db), lodestar_store::latest_schema_version());
    let snaps = lodestar_store::snapshots::list(&db).unwrap();
    let first = snaps
        .iter()
        .find(|s| {
            matches!(
                s.kind,
                lodestar_store::snapshots::Kind::PreMigration { version, .. }
                    if version == V051.schema + 1
            )
        })
        .unwrap_or_else(|| panic!("no snapshot before the first migration: {snaps:?}"));
    assert_eq!(schema_of(&first.path), V051.schema);
    // The rebuilt index replaced v0.5.1's on disk.
    let index = data.join("index");
    let current = lodestar_search::IndexVersion::CURRENT.dir_name();
    assert!(index.join(&current).is_dir(), "no index/{current}");
    assert!(
        !index.join("v5-t1").exists(),
        "v0.5.1's index is still there"
    );

    // The next start opens the upgraded store and the rebuilt index as
    // they are: nothing is rebuilt again.
    let mut server = Server::start(data);
    let port = server.wait_for("app.serving", common::serving_port);
    let cookie = V051.login(port);
    assert!(!notice_required(port, &cookie));
    wait_found(&mut server, port, &cookie, "fixture", &ALL);
    check_queries(&mut server, port, &cookie);
    assert!(
        !server.drain().contains("search.rebuild_started"),
        "{}",
        server.drain()
    );
    server.stop();
}

#[test]
fn a_damaged_v051_store_is_refused_and_left_as_it_was() {
    /// Damages the store file at the path.
    type Damage = fn(&Path);
    /// Overwrites the root page of `table` (`None`: page 1, the header).
    fn overwrite(db: &Path, table: Option<&str>) {
        use lodestar_store::rusqlite::{Connection, OpenFlags};
        let (page, size): (i64, i64) = {
            let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
            let page = match table {
                None => 1,
                Some(t) => conn
                    .query_row(
                        "SELECT rootpage FROM sqlite_schema WHERE type = 'table' AND name = ?1",
                        [t],
                        |r| r.get(0),
                    )
                    .unwrap(),
            };
            let size = conn
                .query_row("PRAGMA page_size", [], |r| r.get(0))
                .unwrap();
            (page, size)
        };
        let mut f = std::fs::OpenOptions::new().write(true).open(db).unwrap();
        std::io::Seek::seek(&mut f, std::io::SeekFrom::Start(((page - 1) * size) as u64)).unwrap();
        f.write_all(&vec![0xde; size as usize]).unwrap();
    }
    // Each with what SQLite says of it.
    let damage: [(&str, Damage, &str); 4] = [
        (
            "settings root page",
            |db| overwrite(db, Some("settings")),
            "malformed",
        ),
        (
            "torrent_files root page",
            |db| overwrite(db, Some("torrent_files")),
            "malformed",
        ),
        ("header", |db| overwrite(db, None), "not a database"),
        (
            "truncated",
            |db| {
                let f = std::fs::OpenOptions::new().write(true).open(db).unwrap();
                f.set_len(50_000).unwrap();
            },
            "malformed",
        ),
    ];
    for (what, damage, said) in damage {
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path();
        V051.copy(data);
        let db = data.join("lodestar.db");
        damage(&db);
        let before = std::fs::read(&db).unwrap();

        let mut server = Server::start(data);
        let status = server.exit();
        let log = server.drain().to_string();
        assert_eq!(status.code(), Some(1), "{what}: {status}\n{log}");
        assert!(!log.contains("panicked"), "{what}:\n{log}");
        assert!(!log.contains("app.serving"), "{what}:\n{log}");
        assert!(log.contains("app.command_failed"), "{what}:\n{log}");
        assert!(log.contains(said), "{what}: no {said:?}:\n{log}");
        assert_eq!(
            std::fs::read(&db).unwrap(),
            before,
            "{what}: the refused start changed the store"
        );
        assert!(
            lodestar_store::snapshots::list(&db).unwrap().is_empty(),
            "{what}: the refused start took a snapshot"
        );
    }
}

/// `lodestar rollback` with this build, as the release notes say to go
/// back: it lists v0.5.1's snapshot, restores it and keeps the upgraded
/// store beside it. The store is v0.5.1's again, with every torrent and
/// its key as they were, and no index of the newer build is
/// left where v0.5.1 would read it. A later start of this build upgrades
/// it again, and the same password still signs in.
#[test]
fn a_rollback_puts_the_v051_store_back_and_it_upgrades_again() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path();
    V051.copy(data);
    let db = data.join("lodestar.db");
    let before = stored(&db);
    assert_eq!(before.0, sorted(&ALL));
    let seal_key = std::fs::read(data.join("seal.key")).unwrap();

    // `swaps`: v0.5.1's index is there, so the rebuilt one replaces it.
    // With none, the new one is built in place.
    let upgrade = |data: &Path, swaps: bool| {
        let mut server = Server::start(data);
        let port = server.wait_for("app.serving", common::serving_port);
        if swaps {
            server.wait_for("the swap to the rebuilt index", |log| {
                log.contains("search.swapped").then_some(())
            });
        }
        let cookie = V051.login(port);
        accept_notice(port, &cookie);
        wait_found(&mut server, port, &cookie, "fixture", &ALL);
        server.stop();
        assert_eq!(schema_of(&db), lodestar_store::latest_schema_version());
    };
    upgrade(data, true);

    let snapshot = format!("lodestar.pre-v{}.db", V051.schema + 1);
    let listed = rollback(data, &[]);
    assert!(listed.contains(&snapshot), "{listed}");
    let restored = rollback(data, &[&snapshot, "--yes"]);
    assert!(
        restored.contains(&format!("schema v{}", V051.schema)),
        "{restored}"
    );

    assert_eq!(schema_of(&db), V051.schema);
    assert_eq!(stored(&db), before);
    assert!(
        std::fs::read(data.join("seal.key")).unwrap() == seal_key,
        "seal.key changed"
    );
    assert!(
        !data.join("index").exists(),
        "the newer build's index is still in place"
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

    upgrade(data, false);
    assert_eq!(stored(&db), before);
}
