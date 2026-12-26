//! What `lodestar import` says about private torrents, through the real
//! binary: before anything is written, on `inspect`, `start` and `resume`,
//! and never in the way of the JSON a script reads.

use std::path::Path;
use std::process::{Command, Output};

use lodestar_store::rusqlite::{Connection, params};
use lodestar_store::{Store, StoreConfig};

const NOTICE: &str = "looks up the ones it imports on the public BitTorrent network";
const LEAVE_OUT: &str = "leave them out first";

/// A Magnetico database (magneticod's v2 layout) with `n` torrents.
fn magnetico(path: &Path, n: u32) {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        "CREATE TABLE torrents (
             id INTEGER PRIMARY KEY, info_hash BLOB NOT NULL UNIQUE, name TEXT NOT NULL,
             total_size INTEGER NOT NULL, discovered_on INTEGER NOT NULL,
             updated_on INTEGER, n_seeders INTEGER, n_leechers INTEGER);
         CREATE TABLE files (
             id INTEGER PRIMARY KEY, torrent_id INTEGER REFERENCES torrents ON DELETE CASCADE,
             size INTEGER NOT NULL, path TEXT NOT NULL, is_readme INTEGER, content TEXT);
         CREATE INDEX file_info_hash_index ON files (torrent_id);
         PRAGMA user_version = 2;
         BEGIN;",
    )
    .unwrap();
    for i in 1..=n {
        let mut hash = [9u8; 20];
        hash[..4].copy_from_slice(&i.to_be_bytes());
        conn.execute(
            "INSERT INTO torrents (id, info_hash, name, total_size, discovered_on)
             VALUES (?1, ?2, ?3, 10, 1700000000)",
            params![i, &hash[..], format!("Imported torrent {i}")],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO files (torrent_id, size, path) VALUES (?1, 10, 'a/b.bin')",
            [i],
        )
        .unwrap();
    }
    conn.execute_batch("COMMIT").unwrap();
}

#[test]
fn an_import_says_what_it_looks_up_before_it_writes() {
    let dir = tempfile::tempdir().unwrap();
    let (db, data) = (dir.path().join("database.sqlite3"), dir.path().join("data"));
    magnetico(&db, 1_200);
    std::fs::create_dir(&data).unwrap();
    drop(Store::open(data.join("lodestar.db"), StoreConfig::default()).unwrap());
    let run = |verb: &[&str], more: &[&str]| -> Output {
        let o = Command::new(env!("CARGO_BIN_EXE_lodestar"))
            .arg("import")
            .args(verb)
            .args(["--source", "magnetico", "--path"])
            .arg(&db)
            .args(more)
            .env("LODESTAR_DATA_DIR", &data)
            .env("PUID", "0")
            .env("PGID", "0")
            .env("LODESTAR_ALLOW_ROOT", "1")
            .output()
            .unwrap();
        assert!(o.status.success(), "{verb:?}: {o:?}");
        o
    };
    let text = |b: &[u8]| String::from_utf8(b.to_vec()).unwrap();

    let out = text(&run(&["inspect"], &[]).stdout);
    for want in ["(1,200)", NOTICE, LEAVE_OUT, "private_marks no"] {
        assert!(out.contains(want), "{want}: {out}");
    }
    // A script's JSON stays JSON; the words go beside it.
    let o = run(&["inspect"], &["--json"]);
    let json: serde_json::Value = serde_json::from_slice(&o.stdout).unwrap();
    assert_eq!(json["capabilities"]["private_marks"], false);
    assert!(text(&o.stderr).contains(NOTICE));

    let err = text(&run(&["start"], &["--limit", "1", "--json"]).stderr);
    let said = err.find(NOTICE).expect(&err);
    assert!(
        said < err.find("Import job 1 started").expect(&err),
        "{err}"
    );
    assert!(err.contains(LEAVE_OUT) && err.contains("Ctrl-C"), "{err}");

    let err = text(&run(&["resume", "1"], &["--json"]).stderr);
    let lines: Vec<_> = (err.lines())
        .filter(|l| l.contains("except those marked private"))
        .collect();
    assert_eq!(lines.len(), 1, "{err}");
}
