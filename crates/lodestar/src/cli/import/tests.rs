use std::path::Path;

use clap::Parser;
use lodestar_store::StoreConfig;
use lodestar_store::rusqlite::{Connection, params};

use super::*;
use crate::cli::{Cli, Command};

fn parse(s: &str) -> Action {
    let cli = Cli::try_parse_from(std::iter::once("lodestar").chain(s.split_whitespace()))
        .unwrap_or_else(|e| panic!("{s}: {e}"));
    match cli.command {
        Some(Command::Import(a)) => a.action,
        c => panic!("{c:?}"),
    }
}

fn source(kind: SourceKind) -> SourceArgs {
    SourceArgs {
        source: kind,
        path: None,
        allow_shares: Vec::new(),
        host: None,
        port: None,
        dbname: None,
        user: None,
        password_file: None,
        ca_file: None,
        allow_plaintext_loopback: false,
    }
}

#[test]
fn parses_every_verb() {
    let Action::Start {
        source: s,
        limit,
        json,
    } = parse(
        "import start --source magnetico --path /db.sqlite3 --allow-share //nas/x --limit 10 --json",
    )
    else {
        panic!()
    };
    assert_eq!(s.source, SourceKind::Magnetico);
    assert_eq!(s.path.as_deref(), Some(Path::new("/db.sqlite3")));
    assert_eq!(s.allow_shares, [PathBuf::from("//nas/x")]);
    assert_eq!((limit, json), (Some(10), true));
    let Action::Inspect { source: s, .. } =
        parse("import inspect --source bitmagnet --host db.lan --port 5433 --password-file pw")
    else {
        panic!()
    };
    assert_eq!(
        (s.host.as_deref(), s.port, s.dbname),
        (Some("db.lan"), Some(5433), None)
    );
    assert_eq!(
        parse("import status"),
        Action::Status {
            job: None,
            json: false
        }
    );
    assert_eq!(
        parse("import status 3 --json"),
        Action::Status {
            job: Some(3),
            json: true
        }
    );
    assert_eq!(parse("import pause 3"), Action::Pause { job: 3 });
    assert_eq!(parse("import cancel 3"), Action::Cancel { job: 3 });
    assert_eq!(
        parse("import remove 3 --yes"),
        Action::Remove {
            job: 3,
            yes: true,
            json: false
        }
    );
    assert!(matches!(
        parse("import resume 3 --source magnetico --path x"),
        Action::Resume { job: 3, .. }
    ));
    // No password on the command line, and a source is required.
    for bad in [
        "import start --source bitmagnet --password p",
        "import start --path x",
        "import start --source sqlite --path x",
        "import start --source bitmagnet --ca-file a --allow-plaintext-loopback",
    ] {
        assert!(
            Cli::try_parse_from(std::iter::once("lodestar").chain(bad.split_whitespace())).is_err(),
            "{bad}"
        );
    }
}

#[test]
fn each_source_takes_only_its_own_flags() {
    let mut m = source(SourceKind::Magnetico);
    assert!(m.check().is_err(), "a path is required");
    m.path = Some("db".into());
    assert!(m.check().is_ok());
    m.host = Some("x".into());
    let Err(Failure::Failed(e)) = m.check() else {
        panic!()
    };
    assert!(e.contains("--host"), "{e}");
    let mut b = source(SourceKind::Bitmagnet);
    assert!(b.check().is_ok());
    b.allow_shares.push("//nas/x".into());
    assert!(b.check().is_err());
}

#[test]
fn a_unix_socket_names_the_plaintext_flag_and_why_it_is_safe() {
    let mut b = source(SourceKind::Bitmagnet);
    b.host = Some("/run/postgresql".into());
    let Err(Failure::Refused(e)) = b.check() else {
        panic!()
    };
    #[cfg(unix)]
    {
        for want in ["--allow-plaintext-loopback", "same machine", "network"] {
            assert!(e.contains(want), "{want}: {e}");
        }
        // The flag is still required, and still enough.
        b.allow_plaintext_loopback = true;
        assert!(b.check().is_ok());
    }
    // Windows has no Unix socket to reach: the flag doesn't help there,
    // so the message points at loopback instead.
    #[cfg(not(unix))]
    {
        assert!(e.contains("127.0.0.1"), "{e}");
        b.allow_plaintext_loopback = true;
        assert!(b.check().is_err());
    }
    // A loopback address without it is left to the library, as before.
    b.host = Some("127.0.0.1".into());
    b.allow_plaintext_loopback = false;
    assert!(b.check().is_ok());
}

#[test]
fn the_private_notice_says_what_each_source_can_tell() {
    let m = private_notice(SourceKind::Magnetico, Some(1_234));
    assert!(
        m.contains("isn't known for any") && m.contains("1,234"),
        "{m}"
    );
    let b = private_notice(SourceKind::Bitmagnet, Some(1_234));
    // PostgreSQL's estimate covers the marked ones too: no number.
    assert!(
        b.contains("never looks up a torrent that Bitmagnet marks private")
            && b.contains("can still be private")
            && !b.contains("1,234"),
        "{b}"
    );
    for n in [m, b] {
        assert!(n.contains("on the public BitTorrent network"), "{n}");
        assert!(
            n.contains("private tracker") && n.contains("leave them out first"),
            "{n}"
        );
    }
}

const NOW: i64 = 1_700_000_000;

/// A Magnetico database with `n` torrents of one file each, in
/// magneticod's v2 layout.
fn magnetico_db(path: &Path, n: u32) {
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
         PRAGMA user_version = 2;",
    )
    .unwrap();
    // In one transaction: each commit is flushed to disk.
    conn.execute_batch("BEGIN").unwrap();
    for i in 1..=n {
        let mut hash = [0u8; 20];
        hash[..4].copy_from_slice(&i.to_be_bytes());
        hash[19] = 7;
        conn.execute(
            "INSERT INTO torrents (id, info_hash, name, total_size, discovered_on)
             VALUES (?1, ?2, ?3, 10, ?4)",
            params![i, &hash[..], format!("Imported torrent {i}"), NOW - 100],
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

/// A data folder with a store Lodestar has set up.
fn data(dir: &Path) -> Config {
    std::fs::create_dir_all(dir).unwrap();
    let config = Config {
        data_dir: dir.to_path_buf(),
        ..Config::default()
    };
    drop(Store::open(config.db_path(), config.store_config()).unwrap());
    config
}

fn magnetico(path: &Path) -> SourceArgs {
    SourceArgs {
        path: Some(path.to_path_buf()),
        ..source(SourceKind::Magnetico)
    }
}

fn job(config: &Config, id: i64) -> ImportJob {
    Store::open(config.db_path(), StoreConfig::default())
        .unwrap()
        .import_job(id)
        .unwrap()
        .unwrap()
}

/// A removal that fails says that it isn't finished and what to do.
#[test]
fn a_failed_removal_says_to_run_it_again() {
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("lodestar.db"), Default::default()).unwrap();
    match remove_all(&mut store, 1) {
        Err(Failure::Failed(m)) => assert!(
            m.starts_with("job 1: ")
                && m.ends_with(
                    ". The removal isn't finished. Run the same command again to finish it."
                ),
            "{m}"
        ),
        other => panic!("{other:?}"),
    }
}

#[test]
fn a_magnetico_pilot_runs_pauses_resumes_and_is_removed() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 700);
    let config = data(&dir.path().join("data"));
    let args = magnetico(&src);

    block_on(inspect(&config, &args, true)).unwrap();
    // The pilot: one batch, then paused.
    block_on(start(&config, &args, Some(1), true, None)).unwrap();
    let j = job(&config, 1);
    assert_eq!((j.control, j.counters.read), (Control::Paused, 500));
    // The same source again is the same job.
    assert!(matches!(
        block_on(start(&config, &args, None, true, None)),
        Err(Failure::Refused(m)) if m.contains("job 1")
    ));
    status(&config, None, true).unwrap();
    block_on(resume(&config, 1, &args, None, true)).unwrap();
    let j = job(&config, 1);
    assert_eq!(
        (j.phase, j.counters.read, j.counters.new),
        (Phase::Indexing, 700, 700)
    );
    assert!(j.counters.conserved());

    // Rolled back: cancelled, then removed.
    run(
        &config,
        ImportArgs {
            action: Action::Cancel { job: 1 },
        },
    )
    .unwrap();
    remove(&config, 1, true, true).unwrap();
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    assert_eq!(store.count().unwrap(), 0);
    assert_eq!(
        store.import_job(1).unwrap().unwrap().counters.new,
        700,
        "history stays"
    );
}

#[test]
fn writing_verbs_refuse_while_the_store_is_open_elsewhere() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 3);
    let config = data(&dir.path().join("data"));
    let server = Store::open(config.db_path(), config.store_config()).unwrap();
    server.count().unwrap();
    let r = block_on(start(&config, &magnetico(&src), None, true, None));
    assert!(
        matches!(&r, Err(Failure::Refused(m)) if m.contains("stopped")),
        "{r:?}"
    );
    // Reading is fine meanwhile.
    block_on(inspect(&config, &magnetico(&src), true)).unwrap();
    status(&config, None, false).unwrap();
    drop(server);
    block_on(start(&config, &magnetico(&src), None, true, None)).unwrap();

    // No store yet: Lodestar sets it up first.
    let fresh = Config {
        data_dir: dir.path().join("fresh"),
        ..Config::default()
    };
    assert!(matches!(
        block_on(start(&fresh, &magnetico(&src), None, true, None)),
        Err(Failure::Refused(m)) if m.contains("Start Lodestar once")
    ));
}

#[test]
fn a_missing_or_refused_source_changes_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let config = data(&dir.path().join("data"));
    let missing = magnetico(&dir.path().join("nope.sqlite3"));
    assert!(matches!(
        block_on(start(&config, &missing, None, true, None)),
        Err(Failure::Refused(m)) if m.contains("[")
    ));
    let not_a_db = dir.path().join("notes.txt");
    std::fs::write(&not_a_db, "hello").unwrap();
    assert!(block_on(inspect(&config, &magnetico(&not_a_db), true)).is_err());
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    assert!(store.import_jobs(None, 10).unwrap().is_empty());
}

#[test]
fn a_legacy_cursor_is_bound_once_to_its_own_dataset() {
    let dir = tempfile::tempdir().unwrap();
    let config = data(&dir.path().join("data"));
    let mut store = open_exclusive(&config).unwrap();
    let dataset = [5u8; 32];
    let new_job = |store: &mut Store, options: &[u8]| {
        store
            .create_import_job(&NewImportJob {
                adapter: bitmagnet::ADAPTER,
                adapter_ver: 1,
                dataset: &dataset,
                schema_sig: &[6; 32],
                options,
                credential: None,
                at: NOW,
            })
            .unwrap()
    };
    let cursor = dir.path().join("import-bitmagnet.cursor");
    let hex = |b: &[u8]| b.iter().map(|b| format!("{b:02x}")).collect::<String>();
    let position = bitmagnet::position(&[9; 20]);
    let write = |set: &[u8]| {
        std::fs::write(
            &cursor,
            format!("bitmagnet-cursor-v2 {} {}\n", hex(set), hex(&position)),
        )
        .unwrap()
    };
    // Another database's cursor is refused before any job exists, and
    // again on a rerun: nothing was left behind to resume past it.
    write(&[1; 32]);
    for _ in 0..2 {
        assert!(matches!(
            check_legacy_cursor(&store, &cursor, &dataset),
            Err(Failure::Refused(_))
        ));
        assert!(store.import_jobs(None, 10).unwrap().is_empty());
    }
    assert!(cursor.exists());
    // No file: nothing to bind.
    let none = dir.path().join("none.cursor");
    assert_eq!(check_legacy_cursor(&store, &none, &dataset).unwrap(), None);

    // A plain `import start` job of the same database isn't a binding.
    let plain = new_job(&mut store, b"");
    store
        .cancel_import_job(plain.id, plain.revision, NOW)
        .unwrap();
    write(&dataset);
    let checked = check_legacy_cursor(&store, &cursor, &dataset)
        .unwrap()
        .unwrap();
    let job = new_job(&mut store, LEGACY_BOUND);
    bind_legacy_cursor(&mut store, &job, &cursor, &checked).unwrap();
    let j = store.import_job(job.id).unwrap().unwrap();
    assert_eq!((j.seq, &j.position, j.counters.read), (1, &position, 0));
    assert!(!cursor.exists(), "set aside, so it's bound once");

    // A crash left the file in place: it's never bound to a second job.
    write(&dataset);
    let r = check_legacy_cursor(&store, &cursor, &dataset);
    assert!(
        matches!(&r, Err(Failure::Refused(m)) if m.contains(&format!("job {}", job.id))),
        "{r:?}"
    );
}

#[test]
fn space_is_estimated_per_torrent_and_refused_when_short() {
    let s = Space {
        per_record: 4096,
        measured: false,
        needed: Some(10),
        free: Some(5),
    };
    assert!(s.short());
    assert!(
        !Space { free: None, ..s }.short(),
        "unknown free space isn't refused"
    );
    let dir = tempfile::tempdir().unwrap();
    let config = data(dir.path());
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    let s = space(&config, &store, Some(1_000));
    assert_eq!((s.per_record, s.measured), (DEFAULT_RECORD_BYTES, false));
    // Plus the WAL the import may grow before a checkpoint.
    assert_eq!(
        s.needed,
        Some(1_000 * DEFAULT_RECORD_BYTES * 125 / 100 + lodestar_store::BULK_WAL_BYTES)
    );
}

#[test]
fn a_run_is_sized_by_its_limit_and_one_batch_of_overshoot() {
    assert_eq!(to_import(Some(1_000_000), None), Some(1_000_000));
    assert_eq!(to_import(Some(1_000_000), Some(200_000)), Some(200_499));
    assert_eq!(to_import(Some(1_000_000), Some(1)), Some(500));
    assert_eq!(to_import(Some(1_000_000), Some(0)), Some(500));
    assert_eq!(to_import(Some(1_000_000), Some(501)), Some(1_000));
    assert_eq!(to_import(Some(300), Some(200_000)), Some(300));
    assert_eq!(to_import(None, Some(1_000)), Some(1_499));
    assert_eq!(to_import(None, None), None);
    assert_eq!(to_import(Some(10), Some(u64::MAX)), Some(10));
}

/// Free space this test's data folder reports, on this thread.
fn with_free<T>(free: u64, f: impl FnOnce() -> T) -> T {
    FREE_FOR_TEST.with(|c| c.set(Some(free)));
    let out = f();
    FREE_FOR_TEST.with(|c| c.set(None));
    out
}

#[test]
fn a_pilot_of_a_source_too_big_for_the_disk_is_accepted_and_the_rest_refused() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 1_200);
    let config = data(&dir.path().join("data"));
    let args = magnetico(&src);
    // Room for one batch of 500 with its 25 % headroom (625 torrents' worth),
    // not for all 1,200 (1,500), on top of the import's WAL.
    let free = 700 * DEFAULT_RECORD_BYTES + lodestar_store::BULK_WAL_BYTES;
    with_free(free, || {
        // Inspect sizes the whole source, and points at a pilot.
        let r = block_on(inspect(&config, &args, true));
        assert!(
            matches!(&r, Err(Failure::Refused(m))
                if m.contains("not enough free space") && m.contains("--limit")),
            "{r:?}"
        );
        // The whole source is refused, and no job is made.
        let r = block_on(start(&config, &args, None, true, None));
        assert!(
            matches!(&r, Err(Failure::Refused(m)) if m.contains("not enough free space")),
            "{r:?}"
        );
        assert!(
            Store::open(config.db_path(), StoreConfig::default())
                .unwrap()
                .import_jobs(None, 10)
                .unwrap()
                .is_empty()
        );
        // A pilot of one batch fits.
        block_on(start(&config, &args, Some(1), true, None)).unwrap();
        let j = job(&config, 1);
        assert_eq!((j.control, j.counters.read), (Control::Paused, 500));
        // Resuming is sized by what's left under its own limit: one more
        // batch fits, the remaining 700 don't.
        block_on(resume(&config, 1, &args, Some(1), true)).unwrap();
        let j = job(&config, 1);
        assert_eq!((j.control, j.counters.read), (Control::Paused, 1_000));
    });
    // The last 200 (250 with headroom) fit where the 700 before didn't.
    with_free(
        300 * DEFAULT_RECORD_BYTES + lodestar_store::BULK_WAL_BYTES,
        || {
            block_on(resume(&config, 1, &args, None, true)).unwrap();
        },
    );
    assert_eq!(job(&config, 1).counters.read, 1_200);
}

#[test]
fn resume_without_a_limit_is_refused_when_the_rest_does_not_fit() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 1_200);
    let config = data(&dir.path().join("data"));
    let args = magnetico(&src);
    with_free(
        700 * DEFAULT_RECORD_BYTES + lodestar_store::BULK_WAL_BYTES,
        || {
            block_on(start(&config, &args, Some(1), true, None)).unwrap();
            let r = block_on(resume(&config, 1, &args, None, true));
            assert!(
                matches!(&r, Err(Failure::Failed(m)) if m.contains("free space")),
                "{r:?}"
            );
            // A limited leg still fits.
            block_on(resume(&config, 1, &args, Some(1), true)).unwrap();
        },
    );
    assert_eq!(job(&config, 1).counters.read, 1_000);
}

fn hash_of(i: u32) -> [u8; 20] {
    let mut h = [0u8; 20];
    h[..4].copy_from_slice(&i.to_be_bytes());
    h[19] = 7;
    h
}

/// The filter the CLI builds is the server's: a hash in a config
/// blocklist file (the floor) and a name your drop rule matches are both
/// refused and tombstoned, through `start` itself.
#[test]
fn start_filters_through_the_servers_floor_and_your_rules() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 5);
    let conn = Connection::open(&src).unwrap();
    conn.execute(
        "UPDATE torrents SET name = 'Badword release' WHERE id = 4",
        [],
    )
    .unwrap();
    drop(conn);
    let blocklist = dir.path().join("floor.txt");
    let hex: String = hash_of(2).iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&blocklist, format!("# test\n{hex}\n")).unwrap();
    let mut config = data(&dir.path().join("data"));
    config.blocklist.files = vec![blocklist];
    {
        let mut store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
        store
            .add_rule("badword", lodestar_filter::Action::Drop.code(), None, None)
            .unwrap();
    }
    block_on(start(&config, &magnetico(&src), None, true, None)).unwrap();
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    let j = store.import_job(1).unwrap().unwrap();
    assert_eq!((j.counters.new, j.counters.filtered), (3, 2));
    for refused in [2, 4] {
        let h = hash_of(refused);
        assert!(
            store
                .find(&lodestar_metainfo::InfoHash(h))
                .unwrap()
                .is_none()
        );
    }
    // The floor hash is held by the floor's own list, synced from the file;
    // the rule's drop leaves a tombstone.
    let floor = store.filter_state().unwrap().cs_hashes;
    assert!(floor.iter().any(|(h, _)| *h == hash_of(2)));
    let tombstones = store.tombstones(10).unwrap();
    assert!(tombstones.iter().any(|t| t.hash == hash_of(4)));
}

/// A source that changed since the job started blocks `resume`, which
/// says why and imports nothing; a read-only connection (the server's
/// readers) is enough to refuse a writing verb.
#[test]
fn resume_refuses_another_source_and_any_reader_blocks_writes() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 600);
    let config = data(&dir.path().join("data"));
    block_on(start(&config, &magnetico(&src), Some(1), true, None)).unwrap();
    let other = dir.path().join("other.sqlite3");
    magnetico_db(&other, 650);
    let r = block_on(resume(&config, 1, &magnetico(&other), None, true));
    assert!(
        matches!(&r, Err(Failure::Failed(m)) if m.contains("isn't the one")),
        "{r:?}"
    );
    let j = job(&config, 1);
    assert_eq!((j.control, j.counters.read), (Control::Blocked, 500));

    let reader = Store::open_reader(config.db_path(), config.store_config()).unwrap();
    reader.count().unwrap();
    for r in [
        run(
            &config,
            ImportArgs {
                action: Action::Cancel { job: 1 },
            },
        ),
        remove(&config, 1, true, true),
    ] {
        assert!(matches!(&r, Err(Failure::Refused(_))), "{r:?}");
    }
    drop(reader);
    // A blocked job must be cancelled before it's removed.
    assert!(
        matches!(remove(&config, 1, true, true), Err(Failure::Refused(m)) if m.contains("cancel"))
    );
}

struct NoFetch;

impl lodestar_sources::Fetcher for NoFetch {
    fn fetch(
        &self,
        _peer: std::net::SocketAddr,
        _key: lodestar_metainfo::InfoHash,
    ) -> lodestar_sources::BoxFuture<
        'static,
        Result<lodestar_peer_wire::Fetched, lodestar_peer_wire::FailureKind>,
    > {
        Box::pin(async { Err(lodestar_peer_wire::FailureKind::Refused) })
    }
}

/// The CLI's filter is the server's: the same store and config give the
/// same verdicts through `filter` and through the server's start (the
/// shared sync, then `Pipeline::start`'s load) for a hash in a config
/// blocklist file, a CS-1 entry, a CS-8 floor signature, a name your
/// drop rule matches, a hash in a floor-marked subscribed list and a
/// torrent nothing matches. A rule source added
/// to one path and not the other fails here.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_cli_and_the_server_build_the_same_filter() {
    use lodestar_classify::{ContentType, FileInfo};
    use lodestar_filter::{Item, payload_sig};

    let dir = tempfile::tempdir().unwrap();
    let blocklist = dir.path().join("floor.txt");
    let hex: String = hash_of(1).iter().map(|b| format!("{b:02x}")).collect();
    std::fs::write(&blocklist, format!("{hex}\n")).unwrap();
    let floor_files = vec![FileInfo::new(vec!["a.bin".into()], 100 << 20)];
    let sig = payload_sig(&floor_files).unwrap();
    assert!(sig.specific);
    // Each path gets its own data folder, seeded alike, so neither reads
    // what the other synced into the store.
    let seeded = |name: &str| {
        let mut config = data(&dir.path().join(name));
        config.blocklist.files = vec![blocklist.clone()];
        let vetted = "https://example.org/vetted.txt";
        config
            .subscriptions
            .lists
            .push(crate::config::SubscribedList {
                url: vetted.into(),
                name: Some("Vetted list".into()),
                kind: crate::config::ListKind::Content,
                format: Some("hashes".into()),
                action: crate::config::ListAction::Quarantine,
                floor: true,
                refresh_hours: None,
            });
        let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
        // The list as the app marked it, with a version already fetched.
        let id = store
            .add_subscription(&lodestar_store::NewSubscription {
                url: vetted,
                name: "Vetted list",
                kind: 0,
                format: Some("hashes"),
                // Not a dropping action: the floor blocks whatever it is.
                action: lodestar_filter::Action::Quarantine.code(),
                floor: true,
                interval_secs: 86_400,
            })
            .unwrap();
        let data = hash_of(6);
        store
            .record_refresh(
                id,
                1,
                &lodestar_store::Refresh::Updated {
                    data: &data,
                    entries: 1,
                    etag: None,
                    last_modified: None,
                },
            )
            .unwrap();
        let origin = lodestar_filter::Origin::Confirmed as u8;
        store.add_cs_hashes(&[hash_of(2)], origin, 1).unwrap();
        store.add_cs_sig(sig.sig, 1).unwrap();
        store
            .add_rule("badword", lodestar_filter::Action::Drop.code(), None, None)
            .unwrap();
        config
    };
    let (config, cli_config) = (seeded("server"), seeded("cli"));

    // The server's start: the shared sync on its own connection, then
    // the pipeline loads the rest from the store.
    let server = {
        let handle = Arc::new(lodestar_pipeline::default_filter());
        let mut control = Store::open(config.db_path(), config.store_config()).unwrap();
        crate::filter_load::sync_sources(
            &mut control,
            &config.subscriptions,
            &config.blocklist_files().unwrap(),
            &handle,
            &Default::default(),
            unix_now(),
        )
        .unwrap();
        drop(control);
        let pipeline = lodestar_pipeline::Pipeline::start_with(
            lodestar_pipeline::PipelineConfig {
                filter: handle.clone(),
                ..Default::default()
            },
            Store::open(config.db_path(), config.store_config()).unwrap(),
            Vec::new(),
            Arc::new(NoFetch),
        )
        .await
        .unwrap();
        pipeline.shutdown().await.unwrap();
        handle.current()
    };
    let (cli, _) = {
        let config = cli_config;
        tokio::task::spawn_blocking(move || {
            let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
            filter(&config, &mut store).unwrap()
        })
        .await
        .unwrap()
    };

    let plain = vec![FileInfo::new(vec!["a.txt".into()], 5)];
    let cases: [([u8; 20], &str, &[FileInfo]); 6] = [
        (hash_of(1), "Some release", &plain),
        (hash_of(2), "Some release", &plain),
        (hash_of(3), "Some release", &floor_files),
        (hash_of(4), "Badword release", &plain),
        (hash_of(6), "Some release", &plain),
        (hash_of(5), "Some release", &plain),
    ];
    for (i, (hash, name, files)) in cases.iter().enumerate() {
        let hashes = [*hash];
        let item = Item {
            hashes: &hashes,
            name,
            files,
            content_type: ContentType::Other,
        };
        let (a, b) = (server.judge(&item, None, 2), cli.judge(&item, None, 2));
        assert_eq!(a.decision, b.decision, "case {i}");
        assert_eq!(a.decision.is_some(), i < 5, "case {i}: {:?}", a.decision);
        if *hash == hash_of(6) {
            // Blocked as the floor, not as an ordinary list.
            let rule = a.decision.as_ref().map(|d| d.rule.id());
            assert_eq!(rule.as_deref(), Some("CS-1b"), "case {i}");
        }
    }
}

/// RP-DEF: a store that was set up but never served (the import needs
/// one; nothing has seeded it) is judged by the import with every pack
/// on, and served that way: the server's start finds it seeded.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_store_imported_into_before_serving_is_seeded_fresh_and_served_with_packs_on() {
    use lodestar_filter::PackRule;
    use lodestar_filter::packs::upgrade::{DEFAULTS_KEY, FRESH_KEY};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 3);
    let config = data(&dir.path().join("data"));
    {
        let store = Store::open(config.db_path(), config.store_config()).unwrap();
        assert_eq!(store.setting_text(FRESH_KEY).unwrap().as_deref(), Some("1"));
    }
    let (engine, config) = {
        let config = config.clone();
        let args = magnetico(&src);
        tokio::task::spawn_blocking(move || {
            block_on(start(&config, &args, None, true, None)).unwrap();
            let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
            let (engine, _) = filter(&config, &mut store).unwrap();
            (engine, config)
        })
        .await
        .unwrap()
    };
    assert!(PackRule::ALL.iter().all(|r| engine.packs.is_on(*r)));
    let handle = Arc::new(lodestar_pipeline::default_filter());
    let pipeline = lodestar_pipeline::Pipeline::start_with(
        lodestar_pipeline::PipelineConfig {
            filter: handle.clone(),
            ..Default::default()
        },
        Store::open(config.db_path(), config.store_config()).unwrap(),
        Vec::new(),
        Arc::new(NoFetch),
    )
    .await
    .unwrap();
    let e = handle.current();
    for r in PackRule::ALL {
        assert!(e.packs.is_on(r), "{}", r.id());
        assert!(!e.pack_versions.state(r).pending(), "{}", r.id());
    }
    let store = pipeline.shutdown().await.unwrap();
    assert_eq!(store.setting_text(FRESH_KEY).unwrap(), None);
    assert_eq!(
        store.setting_text(DEFAULTS_KEY).unwrap().as_deref(),
        Some("1")
    );
}

/// An import into a fresh data folder, before any server start, leaves
/// no core re-judge due: the packs' first seeding, which puts one due,
/// runs before the store is marked as judged by this build's core, so the
/// mark moves past what the import stores and the next start doesn't
/// judge it all again beside the index drain (X-drain-slowdown).
#[test]
fn an_import_into_a_fresh_store_owes_no_core_re_judge() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 3);
    let config = data(&dir.path().join("data"));
    block_on(start(&config, &magnetico(&src), None, true, None)).unwrap();
    let mut store = Store::open(config.db_path(), config.store_config()).unwrap();
    assert_eq!(store.count().unwrap(), 3);
    assert_eq!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap(),
        None
    );
}

/// The import's always-adult mask (X-source-adult-2): Sukebei's bit only,
/// matched by its manifest id, with the Adult content-type code the store
/// marks against; nothing while Sukebei isn't registered.
#[test]
fn the_import_marks_only_sukebeis_bit() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    store.register_source("magnetico", "1", 0).unwrap();
    assert!(adult_sources(&store).unwrap().is_empty());
    let sukebei = store
        .register_source_as(
            lodestar_sources_plugins::nyaa::SUKEBEI_ID,
            "1",
            lodestar_store::SourceState::Disabled,
            0,
        )
        .unwrap();
    store.register_source("nyaa", "1", 0).unwrap();
    let mask = adult_sources(&store).unwrap();
    assert_eq!(mask.0, 1u64 << sukebei.get());
    let mark = mask.store_mark();
    assert_eq!(mark.sources, 1u64 << sukebei.get());
    assert_eq!(
        mark.content_type,
        lodestar_classify::ContentType::Adult.code()
    );
}

/// The mask comes from the manifests, not a list of names
/// (X-adult-catalogue): a second always-adult plugin is masked too, and a
/// registered plugin that isn't always adult never is.
#[test]
fn the_import_masks_any_always_adult_manifest() {
    use lodestar_sources::SourcePlugin;
    let nyaa = lodestar_sources_plugins::nyaa::Nyaa::new()
        .manifest()
        .clone();
    let extra = lodestar_sources::Manifest {
        id: "extra_adult",
        always_adult: true,
        ..nyaa.clone()
    };
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let plain = store.register_source(nyaa.id, "1", 0).unwrap();
    assert!(
        adult_sources_of(&store, [&nyaa, &extra])
            .unwrap()
            .is_empty()
    );
    let id = store.register_source(extra.id, "1", 0).unwrap();
    let mask = adult_sources_of(&store, [&nyaa, &extra]).unwrap();
    assert_eq!(mask.0, 1u64 << id.get());
    assert!(!mask.has(plain));
}

/// With every plugin in the catalogue registered, the import's mask is
/// exactly the bits of the catalogue's always-adult ones.
#[test]
fn the_import_mask_is_the_catalogues_always_adult_set() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let mut want = 0u64;
    for m in lodestar_sources_plugins::catalogue::manifests() {
        let id = store.register_source(m.id, "1", 0).unwrap();
        if m.always_adult {
            want |= 1u64 << id.get();
        }
    }
    assert_ne!(want, 0);
    assert_eq!(adult_sources(&store).unwrap().0, want);
}

/// `lodestar import start` end to end (X-source-adult-2): a hash only an
/// always-adult source (Sukebei) has claimed is stored Adult, with that
/// source's bit; the dump's other records aren't affected. Only the CLI's
/// own mark makes this happen: the driver doesn't set it.
#[test]
fn start_stores_a_hash_sukebei_claims_as_adult() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 3);
    let config = data(&dir.path().join("data"));
    let sukebei = {
        let mut store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
        let s = store
            .register_source(lodestar_sources_plugins::nyaa::SUKEBEI_ID, "1", NOW)
            .unwrap();
        let claims = lodestar_store::claims::Claims {
            name: Some("claimed".into()),
            ..Default::default()
        };
        store
            .put_unverified(&[lodestar_store::unverified::NewUnverified {
                network: lodestar_store::unverified::Network::Bt,
                key: &hash_of(1),
                source: s,
                private_source: false,
                claims: Some(&claims),
                at: NOW,
            }])
            .unwrap();
        s
    };
    block_on(start(&config, &magnetico(&src), None, true, None)).unwrap();
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    let adult = Some(lodestar_classify::ContentType::Adult.code());
    let row = |i| {
        let id = store
            .find(&lodestar_metainfo::InfoHash(hash_of(i)))
            .unwrap()
            .expect("stored");
        let t = store.torrent(id).unwrap().unwrap();
        (
            t.sources & (1u64 << sukebei.get()) != 0,
            store.content_type(id).unwrap(),
        )
    };
    assert_eq!(row(1), (true, adult));
    for i in [2, 3] {
        let (bit, class) = row(i);
        assert!(!bit && class != adult, "{i}");
    }
}

/// `status` only reads: it answers while another connection is writing
/// (as the running server does), and while a writing verb holds the store
/// to itself it says so plainly once the busy timeout runs out, instead of
/// a bare "database is locked". Writing verbs still refuse beside it.
#[test]
fn status_reads_beside_a_writer_and_names_a_command_holding_the_store() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 600);
    let config = data(&dir.path().join("data"));
    block_on(start(&config, &magnetico(&src), Some(1), true, None)).unwrap();

    // A writer with a transaction open, as the server has while it writes.
    let server = Store::open(config.db_path(), config.store_config()).unwrap();
    server
        .connection()
        .execute_batch("BEGIN IMMEDIATE; UPDATE settings SET value = value WHERE 0;")
        .unwrap();
    status(&config, None, false).unwrap();
    status(&config, Some(1), true).unwrap();
    server.connection().execute_batch("COMMIT;").unwrap();
    drop(server);

    // An import holds the store to itself.
    let import = open_exclusive(&config).unwrap();
    let began = std::time::Instant::now();
    for r in [status(&config, None, false), status(&config, Some(1), true)] {
        assert!(
            matches!(&r, Err(Failure::Refused(m))
                if m.contains("lodestar import status` again") && m.contains("Ctrl-C")),
            "{r:?}"
        );
    }
    let r = block_on(inspect(&config, &magnetico(&src), true));
    assert!(
        matches!(&r, Err(Failure::Refused(m)) if m.contains("lodestar import inspect` again")),
        "{r:?}"
    );
    // Bounded by the store's busy timeout per call, with room to spare.
    assert!(began.elapsed() < std::time::Duration::from_secs(60));
    // No second writer beside it.
    let r = run(
        &config,
        ImportArgs {
            action: Action::Pause { job: 1 },
        },
    );
    assert!(matches!(&r, Err(Failure::Refused(_))), "{r:?}");
    let r = block_on(resume(&config, 1, &magnetico(&src), None, true));
    assert!(matches!(&r, Err(Failure::Refused(_))), "{r:?}");
    drop(import);

    // Free again: it reads.
    status(&config, Some(1), false).unwrap();
}

/// While an import holds the store, `status` shows that import's live
/// progress from its side file: for no job named, or its own job. Another
/// job, a stale file or none gives the plain refusal. The run removes its
/// file when it ends.
#[test]
fn status_shows_a_running_imports_live_progress() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 600);
    let config = data(&dir.path().join("data"));
    // The file is gone as soon as the run returns, inside the runtime, not
    // only once the runtime is torn down.
    let data_dir = config.data_dir.clone();
    block_on(async {
        start(&config, &magnetico(&src), Some(1), true, None).await?;
        assert!(!progress::path(&data_dir).exists(), "removed by the run");
        Ok(())
    })
    .unwrap();
    // The run wrote its file at start, handed it its batch, then removed it.
    assert!(progress::tests::counted(&config.data_dir, "written") >= 1);
    assert!(progress::tests::counted(&config.data_dir, "saved") >= 1);
    assert!(
        !progress::path(&config.data_dir).exists(),
        "the run removed its file"
    );

    let import = open_exclusive(&config).unwrap();
    let counters = ImportCounters {
        read: 500,
        new: 500,
        ..ImportCounters::default()
    };
    let live = progress::Writer::start(&config.data_dir, 1, "magnetico", unix_now(), &counters);
    // What status prints: the live view, in the same words and keys.
    let p = progress::read(&config.data_dir, unix_now()).unwrap();
    let text = live_text(&p, p.updated_at + 3);
    assert!(
        text.starts_with("Job 1 (magnetico): importing now. 500 read: 500 new"),
        "{text}"
    );
    assert!(text.contains("updated 3 s ago"), "{text}");
    let out = live_json(&p);
    let job = &out[0];
    assert_eq!(job["phase"], Phase::Reading.label());
    assert_eq!(job["control"], Control::Running.label());
    assert_eq!(job["live"], true);
    assert_eq!(job["counters"]["read"], 500);
    let normal = ["job", "source", "phase", "control", "reason", "counters"];
    let normal = normal.iter().chain(&[
        "waiting_candidates",
        "created_at",
        "updated_at",
        "finished_at",
    ]);
    for key in normal {
        assert!(job.get(key).is_some(), "{key} missing: {out}");
    }
    let counter_keys: Vec<_> = counters_json(&ImportCounters::default())
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    for key in counter_keys {
        assert!(job["counters"].get(&key).is_some(), "counter {key} missing");
    }
    status(&config, None, false).unwrap();
    status(&config, None, true).unwrap();
    status(&config, Some(1), false).unwrap();
    let r = status(&config, Some(2), false);
    assert!(
        matches!(&r, Err(Failure::Refused(m)) if m.contains("lodestar import status` again")),
        "{r:?}"
    );
    drop(live);
    let r = status(&config, None, false);
    assert!(matches!(&r, Err(Failure::Refused(_))), "no file: {r:?}");
    drop(import);
    status(&config, Some(1), false).unwrap();

    // The full status lists the same keys, with "live": false.
    let full = job_json(&self::job(&config, 1));
    let live = &live_json(&p)[0];
    let keys = |v: &serde_json::Value| {
        let mut k: Vec<String> = v.as_object().unwrap().keys().cloned().collect();
        k.sort();
        k
    };
    let mut live_keys = keys(live);
    live_keys.retain(|k| k != "run_started_at");
    assert_eq!(keys(&full), live_keys);
    assert_eq!(full["live"], false);
    assert_eq!(keys(&full["counters"]), keys(&live["counters"]));
}

/// A clean shutdown's hot-column snapshot of the store as it is now, in
/// the folder the server uses.
fn snapshot_hot(config: &Config) {
    let mut store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    let hot = lodestar_store::HotColumns::new();
    store.load_hot(&hot).unwrap();
    lodestar_pipeline::save_hot(&mut store, &hot, &config.data_dir.join("hot")).unwrap();
}

/// The next start's hot columns, and whether they came from the snapshot.
fn start_hot(config: &Config) -> (lodestar_store::HotColumns, bool) {
    let mut store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    lodestar_pipeline::open_hot(&mut store, &config.data_dir.join("hot")).unwrap()
}

fn torrent_ids(config: &Config) -> Vec<u64> {
    let store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    let mut stmt = store
        .connection()
        .prepare("SELECT id FROM torrents ORDER BY id")
        .unwrap();
    stmt.query_map([], |r| r.get::<_, i64>(0))
        .unwrap()
        .map(|id| id.unwrap() as u64)
        .collect()
}

/// X-import-hot-stamp: an offline import (start, resume) or removal marks
/// the hot-column snapshot stale before its first write, so the next start
/// rebuilds the columns and sees the torrents it changed. A verb that
/// doesn't change torrents (cancel) keeps the snapshot.
#[test]
fn an_offline_import_makes_the_next_start_rebuild_the_hot_columns() {
    use lodestar_store::{Col, NEVER};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 700);
    let config = data(&dir.path().join("data"));
    let args = magnetico(&src);

    // Start: the pilot's first batch.
    snapshot_hot(&config);
    block_on(start(&config, &args, Some(1), true, None)).unwrap();
    let ids = torrent_ids(&config);
    assert_eq!(ids.len(), 500);
    let (hot, from_snapshot) = start_hot(&config);
    assert!(!from_snapshot, "start must mark the snapshot stale");
    assert!(ids.iter().all(|&id| hot.get(Col::LastSeen, id) != NEVER));

    // Resume: the rest.
    snapshot_hot(&config);
    block_on(resume(&config, 1, &args, None, true)).unwrap();
    let all = torrent_ids(&config);
    assert_eq!(all.len(), 700);
    let (hot, from_snapshot) = start_hot(&config);
    assert!(!from_snapshot, "resume must mark the snapshot stale");
    assert!(all.iter().all(|&id| hot.get(Col::LastSeen, id) != NEVER));

    // Cancel changes no torrent: the snapshot stays good.
    snapshot_hot(&config);
    run(
        &config,
        ImportArgs {
            action: Action::Cancel { job: 1 },
        },
    )
    .unwrap();
    assert!(start_hot(&config).1, "cancel keeps the snapshot");

    // Remove takes the torrents back: the snapshot still has them.
    snapshot_hot(&config);
    remove(&config, 1, true, true).unwrap();
    assert!(torrent_ids(&config).is_empty());
    let (hot, from_snapshot) = start_hot(&config);
    assert!(!from_snapshot, "remove must mark the snapshot stale");
    assert!(all.iter().all(|&id| hot.get(Col::LastSeen, id) == NEVER));
}

/// The stamp is cleared at the start of the run, after the source and the
/// job are checked: a start or resume refused before then wrote no
/// torrent, and leaves the snapshot good.
#[test]
fn an_import_refused_before_its_first_write_keeps_the_hot_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 700);
    let config = data(&dir.path().join("data"));
    let missing = magnetico(&dir.path().join("nope.sqlite3"));
    snapshot_hot(&config);
    assert!(block_on(start(&config, &missing, None, true, None)).is_err());
    assert!(start_hot(&config).1, "a refused start keeps the snapshot");

    // A real job: its pilot, then a resume whose source has gone, and a
    // second start of the same source.
    block_on(start(&config, &magnetico(&src), Some(1), true, None)).unwrap();
    snapshot_hot(&config);
    assert!(block_on(resume(&config, 1, &missing, None, true)).is_err());
    assert!(matches!(
        block_on(start(&config, &magnetico(&src), None, true, None)),
        Err(Failure::Refused(m)) if m.contains("job 1")
    ));
    assert!(start_hot(&config).1, "a refused resume keeps the snapshot");
}

/// X-import-hot-stamp: the stamp is cleared before the first batch is
/// written, not after the run, so an import that dies part-way (the
/// process killed after its first batch) still makes the next start
/// rebuild the columns and see what that batch stored.
#[test]
fn an_import_that_dies_after_its_first_batch_still_forces_a_rebuild() {
    use lodestar_store::{Col, NEVER};
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 700);
    let config = data(&dir.path().join("data"));
    snapshot_hot(&config);
    // Stopped right after the first batch commits, as a kill would: no
    // code after the driver's run gets to execute.
    super::AFTER_BATCH.with(|h| {
        *h.borrow_mut() = Some(Box::new(|c: &ImportCounters| {
            panic!("simulated crash after {} records", c.read)
        }))
    });
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        block_on(start(&config, &magnetico(&src), None, true, None))
    }));
    super::AFTER_BATCH.with(|h| *h.borrow_mut() = None);
    assert!(died.is_err(), "the run was stopped part-way");

    let ids = torrent_ids(&config);
    assert_eq!(ids.len(), 500, "only the first batch is stored");
    let (hot, from_snapshot) = start_hot(&config);
    assert!(!from_snapshot, "the clear must come before the first batch");
    assert!(ids.iter().all(|&id| hot.get(Col::LastSeen, id) != NEVER));
}

#[test]
fn a_disk_that_fills_during_a_run_blocks_the_job_between_batches() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("database.sqlite3");
    magnetico_db(&src, 1_200);
    let config = data(&dir.path().join("data"));
    let args = magnetico(&src);
    let plenty = 10_000 * DEFAULT_RECORD_BYTES + lodestar_store::BULK_WAL_BYTES;
    // Room for the whole source at the start; after the first batch
    // commits, the disk holds less than one more batch needs.
    super::AFTER_BATCH.with(|h| {
        *h.borrow_mut() = Some(Box::new(|_: &ImportCounters| {
            FREE_FOR_TEST.with(|c| c.set(Some(lodestar_store::BULK_WAL_BYTES)));
        }))
    });
    let r = with_free(plenty, || block_on(start(&config, &args, None, true, None)));
    super::AFTER_BATCH.with(|h| *h.borrow_mut() = None);
    assert!(
        matches!(&r, Err(Failure::Failed(m))
            if m.contains("is blocked") && m.contains("enough free space")),
        "{r:?}"
    );
    let j = job(&config, 1);
    assert_eq!(
        (j.control, j.reason, j.counters.read, j.seq),
        (Control::Blocked, Some(Reason::NoSpace), 500, 1)
    );

    // Resuming is checked the same way as at the start: while short, it
    // stays blocked with nothing more read.
    let r = with_free(lodestar_store::BULK_WAL_BYTES, || {
        block_on(resume(&config, 1, &args, None, true))
    });
    assert!(
        matches!(&r, Err(Failure::Failed(m)) if m.contains("enough free space")),
        "{r:?}"
    );
    assert_eq!(job(&config, 1).counters.read, 500);
    // With room again, it carries on from its cursor and finishes.
    with_free(plenty, || block_on(resume(&config, 1, &args, None, true))).unwrap();
    assert_eq!(job(&config, 1).counters.read, 1_200);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_bitmagnet_route_is_read_from_the_store_and_the_crawl_interface() {
    use lodestar_integrations::net::{Route, SocksDns};
    let dir = tempfile::tempdir().unwrap();
    let config = data(dir.path());
    let mut store = Store::open(config.db_path(), StoreConfig::default()).unwrap();
    async fn routed(
        config: &Config,
        store: Option<&Store>,
    ) -> Outcome<Option<lodestar_integrations::net::Route>> {
        bitmagnet_route(config, store, Ok(None))
            .await
            .map(|d| d.route().cloned())
    }
    // Nothing saved, or no store yet: direct.
    assert_eq!(
        routed(&config, Some(&store)).await.ok(),
        Some(Some(Route::Direct))
    );
    assert_eq!(routed(&config, None).await.ok(), Some(Some(Route::Direct)));
    // The crawl interface saved in the app.
    store
        .set_settings_text(&[("settings.crawler.interface", "\"wg0\"")])
        .unwrap();
    assert_eq!(
        routed(&config, Some(&store)).await.ok(),
        Some(Some(Route::Interface("wg0".into())))
    );
    // The importer's own setting comes first.
    store
        .set_settings_text(&[("sources.egress.bitmagnet", "socks5 10.8.0.1 1080 auto")])
        .unwrap();
    match routed(&config, Some(&store)).await.ok() {
        Some(Some(Route::Socks5(s))) => {
            assert_eq!(s.proxy, "10.8.0.1:1080".parse().unwrap());
            assert_eq!(s.dns, SocksDns::Proxy);
        }
        other => panic!("{other:?}"),
    }
    // A setting that doesn't read refuses.
    store
        .set_settings_text(&[("sources.egress.bitmagnet", "socks5 nope")])
        .unwrap();
    assert!(matches!(
        routed(&config, Some(&store)).await,
        Err(Failure::Refused(m)) if m == route::SETTING_UNREADABLE
    ));
    // An interface that doesn't read: every connection is refused.
    let bad = if cfg!(windows) { " wg0" } else { "a/b" };
    store
        .set_settings_text(&[
            ("sources.egress.bitmagnet", "direct"),
            ("settings.crawler.interface", &format!("\"{bad}\"")),
        ])
        .unwrap();
    assert_eq!(routed(&config, Some(&store)).await.ok(), Some(None));
}

/// An import killed part-way, as [`AFTER_BATCH`] stops one: its job is
/// left running in `reading`, with no process. Returns the source.
fn killed_after_first_batch(dir: &Path, config: &Config) -> SourceArgs {
    let src = dir.join("database.sqlite3");
    magnetico_db(&src, 1_200);
    super::AFTER_BATCH.with(|h| {
        *h.borrow_mut() = Some(Box::new(|c: &ImportCounters| {
            panic!("simulated crash after {} records", c.read)
        }))
    });
    let died = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        block_on(start(config, &magnetico(&src), None, true, None))
    }));
    super::AFTER_BATCH.with(|h| *h.borrow_mut() = None);
    assert!(died.is_err(), "the run was stopped part-way");
    let j = job(config, 1);
    assert_eq!(
        (j.control, j.phase, j.counters.read),
        (Control::Running, Phase::Reading, 500)
    );
    magnetico(&src)
}

/// IMP-03: `status` shows a killed import as interrupted before anything
/// records it, and writes nothing; the next writing verb records it.
#[test]
fn status_shows_a_killed_import_as_interrupted_and_the_next_verb_records_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = data(&dir.path().join("data"));
    killed_after_first_batch(dir.path(), &config);

    // Read without contention: shown interrupted, not yet recorded.
    status(&config, None, false).unwrap();
    status(&config, Some(1), true).unwrap();
    let stored = job(&config, 1);
    assert_eq!(stored.control, Control::Running, "status writes nothing");
    let shown = as_shown(vec![stored.clone()]);
    assert_eq!(
        (shown[0].0.control, shown[0].0.reason, shown[0].1),
        (Control::Blocked, Some(Reason::Interrupted), true)
    );
    assert_eq!(shown[0].0.phase, Phase::Reading);
    // What the store already says is shown as it is.
    let mut paused = stored.clone();
    paused.control = Control::Paused;
    let mut indexing = stored;
    indexing.phase = Phase::Indexing;
    for j in [paused, indexing] {
        assert_eq!(as_shown(vec![j.clone()]), [(j, false)]);
    }

    // Held by another process (an import's exclusive lock): `status`
    // can't read the jobs, so it shows nothing of them, and still writes
    // nothing.
    let held = Connection::open(config.db_path()).unwrap();
    held.pragma_update(None, "locking_mode", "EXCLUSIVE")
        .unwrap();
    held.execute_batch("BEGIN IMMEDIATE; COMMIT;").unwrap();
    assert!(matches!(
        status(&config, Some(1), true),
        Err(Failure::Refused(_))
    ));
    drop(held);
    assert_eq!(job(&config, 1).control, Control::Running);

    // Any writing verb takes the store through `open_exclusive`, which
    // records it before the verb acts.
    drop(open_exclusive(&config).unwrap());
    let j = job(&config, 1);
    assert_eq!(
        (j.control, j.reason, j.phase),
        (Control::Blocked, Some(Reason::Interrupted), Phase::Reading)
    );
    assert_eq!(as_shown(vec![j.clone()]), [(j, false)], "recorded now");
}

/// IMP-03: `resume` of a killed import revalidates it: the rest of the
/// source (700 torrents) doesn't fit, though the next batch would, so
/// it's refused and blocked as `no_space` with nothing more read. Before,
/// a job left running skipped `resume_import_job`'s check for the whole
/// rest and read on while each batch fitted.
#[test]
fn resume_of_a_killed_import_revalidates_it() {
    let dir = tempfile::tempdir().unwrap();
    let config = data(&dir.path().join("data"));
    let args = killed_after_first_batch(dir.path(), &config);
    // Room for the next batch, not for the 700 torrents left.
    let (batch, rest) = {
        let store = Store::open(config.db_path(), config.store_config()).unwrap();
        let rest = space(&config, &store, Some(700)).needed.unwrap();
        (batch_floor(&config, &store, Some(700)), rest)
    };
    assert!(batch < rest);
    let r = with_free(batch, || block_on(resume(&config, 1, &args, None, true)));
    assert!(
        matches!(&r, Err(Failure::Failed(m)) if m.contains("can't carry on") && m.contains("free space")),
        "{r:?}"
    );
    let j = job(&config, 1);
    assert_eq!(
        (j.control, j.reason, j.counters.read),
        (Control::Blocked, Some(Reason::NoSpace), 500)
    );
    // With room, it carries on from its cursor and finishes.
    let plenty = 10_000 * DEFAULT_RECORD_BYTES + lodestar_store::BULK_WAL_BYTES;
    with_free(plenty, || block_on(resume(&config, 1, &args, None, true))).unwrap();
    let j = job(&config, 1);
    assert_eq!((j.phase, j.counters.read), (Phase::Indexing, 1_200));
}

/// X-importer-proxy-login: `lodestar import egress` saves the importer's
/// route and its proxy login; an import signs in with it.
mod proxy_login {
    use super::*;
    use crate::cli::import::egress::{self, Change};
    use crate::cli::import::route::tests::{PASS, USER, login_socks};
    use lodestar_sources::consent::{SOCKS5_PASSWORD, SOCKS5_USERNAME};
    use lodestar_sources_importers::bitmagnet::Dial;

    fn login(user: &str, pass: &str) -> Change {
        Change::Save(egress::read_login(format!("{user}\n{pass}\n").as_bytes()).unwrap())
    }

    fn socks(port: u16) -> String {
        format!("socks5 127.0.0.1 {port} proxy")
    }

    /// An import's connection to `db.example`, through the saved route and
    /// login, as the verbs open it.
    async fn import_dial(config: &Config) -> Result<(), Failure> {
        let store = open_exclusive(config)?;
        let (store, login) = saved_login(store, config, &source(SourceKind::Bitmagnet))?;
        let dialer = bitmagnet_route(config, Some(&store), login).await?;
        // Who listens can't be told on macOS: refused there.
        #[cfg(not(any(target_os = "linux", windows)))]
        let dialer = dialer.trusting();
        dialer
            .dial("db.example", 5432)
            .await
            .map(drop)
            .map_err(|r| Failure::Refused(r.to_string()))
    }

    fn saved_names(config: &Config) -> Vec<String> {
        Store::open_reader(config.db_path(), config.store_config())
            .unwrap()
            .source_secret_names(bitmagnet::ADAPTER)
            .unwrap()
    }

    fn saved_route(config: &Config) -> Option<String> {
        Store::open_reader(config.db_path(), config.store_config())
            .unwrap()
            .source_setting(bitmagnet::ADAPTER, lodestar_store::SourceSetting::Egress)
            .unwrap()
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_saved_login_round_trips_and_an_import_signs_in_with_it() {
        let dir = tempfile::tempdir().unwrap();
        let config = data(dir.path());
        let (port, seen) = login_socks(Some((USER, PASS))).await;
        egress::set(&config, &socks(port), login(USER, PASS)).unwrap();

        // `show` says a login is saved, and never what it is.
        let text = egress::shown(&config, false).unwrap();
        assert!(text.contains(&format!("Route: {}", socks(port))), "{text}");
        assert!(text.contains("Proxy login saved: yes"), "{text}");
        let json = egress::shown(&config, true).unwrap();
        assert!(json.contains("\"login_saved\":\"yes\""), "{json}");
        // The store holds it sealed: neither value appears in any row.
        let conn = Connection::open(config.db_path()).unwrap();
        let mut stmt = conn.prepare("SELECT key, value FROM settings").unwrap();
        let rows: Vec<(String, Vec<u8>)> = stmt
            .query_map([], |r| {
                let v = match r.get_ref(1)? {
                    lodestar_store::rusqlite::types::ValueRef::Text(t)
                    | lodestar_store::rusqlite::types::ValueRef::Blob(t) => t.to_vec(),
                    _ => Vec::new(),
                };
                Ok((r.get(0)?, v))
            })
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        drop(stmt);
        drop(conn);
        for (key, value) in &rows {
            for secret in [USER, PASS] {
                assert!(
                    !value.windows(secret.len()).any(|w| w == secret.as_bytes()),
                    "{key} holds it in plaintext"
                );
            }
        }
        for text in [&text, &json] {
            assert!(!text.contains(USER) && !text.contains(PASS), "{text}");
        }

        // An import signs in with it, offering only the login method.
        import_dial(&config).await.unwrap();
        let seen = seen.lock().unwrap();
        assert_eq!(seen.offered, [vec![2u8]]);
        assert_eq!(seen.connected, [b"db.example".to_vec()]);
    }

    #[test]
    fn a_route_keeps_removes_or_replaces_the_login_as_asked() {
        let dir = tempfile::tempdir().unwrap();
        let config = data(dir.path());
        let both = vec![SOCKS5_PASSWORD.to_string(), SOCKS5_USERNAME.to_string()];
        egress::set(&config, &socks(1080), login(USER, PASS)).unwrap();
        assert_eq!(saved_names(&config), both);
        // The same proxy saved again without a login keeps it, its lookup
        // setting changed or not.
        let local = "socks5 127.0.0.1 1080 local";
        egress::set(&config, local, Change::Keep).unwrap();
        assert_eq!(saved_route(&config).as_deref(), Some(local));
        assert_eq!(saved_names(&config), both);
        // Another proxy doesn't get it: refused, and nothing changes.
        for other in [socks(1081), "socks5 10.0.0.9 1080 proxy".to_string()] {
            assert_eq!(
                egress::set(&config, &other, Change::Keep),
                Err(Failure::Refused(egress::LOGIN_FOR_ANOTHER_PROXY.into())),
                "{other}"
            );
            assert_eq!(saved_route(&config).as_deref(), Some(local));
            assert_eq!(saved_names(&config), both);
        }
        // --no-login removes it, and another proxy is then fine.
        egress::set(&config, &socks(1081), Change::Remove).unwrap();
        assert!(saved_names(&config).is_empty());
        egress::set(&config, &socks(1082), Change::Keep).unwrap();
        // A direct route removes it, and takes none.
        egress::set(&config, &socks(1080), login(USER, PASS)).unwrap();
        egress::set(&config, "direct", Change::Keep).unwrap();
        assert_eq!(saved_route(&config).as_deref(), Some("direct"));
        assert!(saved_names(&config).is_empty());
        assert!(matches!(
            egress::set(&config, "direct", login(USER, PASS)),
            Err(Failure::Refused(_))
        ));
        // Text the route's reader can't decode is never stored, and isn't
        // quoted back: a word in the wrong place could be a password.
        for bad in [
            "socks5 nope",
            "socks5 10.0.0.1 0 proxy",
            "proxy 10.0.0.1 1080 auto",
            "",
            "socks5 10.0.0.1 1080 proxy qz-secret-word",
        ] {
            assert_eq!(
                egress::set(&config, bad, Change::Keep),
                Err(Failure::Refused(egress::NOT_A_ROUTE.into())),
                "{bad:?}"
            );
            assert_eq!(saved_route(&config).as_deref(), Some("direct"));
        }
        // `clear` removes both.
        egress::set(&config, &socks(1080), login(USER, PASS)).unwrap();
        egress::run(&config, egress::EgressAction::Clear).unwrap();
        assert_eq!(saved_route(&config), None);
        assert!(saved_names(&config).is_empty());
        assert!(
            egress::shown(&config, false)
                .unwrap()
                .contains("Proxy login saved: no")
        );
    }

    /// Sets a route with a login, another login, a route without one, and
    /// clears both, checking each took and that nothing is left at the end.
    async fn change_everything(config: &Config) {
        let both = [SOCKS5_PASSWORD, SOCKS5_USERNAME];
        let (port, seen) = login_socks(Some((USER, PASS))).await;
        let route = socks(port);
        // Another login first, then the one the proxy takes.
        egress::set(config, &route, login("someone", "else")).unwrap();
        assert_eq!(saved_names(config), both);
        assert!(matches!(
            import_dial(config).await,
            Err(Failure::Refused(m)) if m.contains("proxy_login_refused")
        ));
        egress::set(config, &route, login(USER, PASS)).unwrap();
        assert_eq!(saved_names(config), both);
        import_dial(config).await.unwrap();
        assert_eq!(seen.lock().unwrap().connected.len(), 1);
        // The login goes on its own, and with the route.
        egress::set(config, &route, Change::Remove).unwrap();
        assert_eq!(saved_route(config), Some(route.clone()));
        assert!(saved_names(config).is_empty());
        egress::set(config, &route, login(USER, PASS)).unwrap();
        egress::run(config, egress::EgressAction::Clear).unwrap();
        assert_eq!(saved_route(config), None);
        assert!(saved_names(config).is_empty());
    }

    fn registered(config: &Config) -> bool {
        Store::open_reader(config.db_path(), config.store_config())
            .unwrap()
            .sources()
            .unwrap()
            .iter()
            .any(|s| s.plugin == bitmagnet::ADAPTER)
    }

    /// An import registers `bitmagnet` as a source; its route and login can
    /// still be set, changed and cleared after it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_route_and_login_change_after_an_import_has_registered_it() {
        let dir = tempfile::tempdir().unwrap();
        // As `run_job` registers it.
        let config = data(&dir.path().join("a"));
        open_exclusive(&config)
            .unwrap()
            .register_source(bitmagnet::ADAPTER, "1", NOW)
            .unwrap();
        assert!(registered(&config));
        change_everything(&config).await;

        // By an import job that carries on from the old command's cursor.
        let config = data(&dir.path().join("b"));
        egress::set(&config, &socks(1080), login(USER, PASS)).unwrap();
        let mut store = open_exclusive(&config).unwrap();
        let job = store
            .create_import_job(&NewImportJob {
                adapter: bitmagnet::ADAPTER,
                adapter_ver: 1,
                dataset: &[5; 32],
                schema_sig: &[6; 32],
                options: LEGACY_BOUND,
                credential: None,
                at: NOW,
            })
            .unwrap();
        let cursor = dir.path().join("import-bitmagnet.cursor");
        std::fs::write(&cursor, "bound").unwrap();
        bind_legacy_cursor(&mut store, &job, &cursor, &bitmagnet::position(&[9; 20])).unwrap();
        // Taking the import back leaves the route and login: they're the
        // importer's, not the job's.
        let j = store.import_job(job.id).unwrap().unwrap();
        store.cancel_import_job(j.id, j.revision, NOW).unwrap();
        drop(store);
        remove(&config, job.id, true, true).unwrap();
        assert!(registered(&config));
        assert_eq!(saved_route(&config), Some(socks(1080)));
        assert_eq!(saved_names(&config), [SOCKS5_PASSWORD, SOCKS5_USERNAME]);
        change_everything(&config).await;
    }

    /// The store the released v0.5.1 left after a Bitmagnet import
    /// (`tests/fixtures/v051`): it had no `import egress`, so its importer
    /// was always registered before a route could be saved.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_route_and_login_are_saved_in_a_store_v051_imported_into() {
        let dir = tempfile::tempdir().unwrap();
        let config = Config {
            data_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        let gz = include_bytes!("../../../tests/fixtures/v051/data/lodestar.db.gz");
        let mut raw = Vec::new();
        std::io::Read::read_to_end(&mut flate2::read::GzDecoder::new(&gz[..]), &mut raw).unwrap();
        std::fs::write(config.db_path(), raw).unwrap();
        // Brought to this build's schema, as its first start does.
        drop(Store::open(config.db_path(), config.store_config()).unwrap());
        assert!(registered(&config), "v0.5.1's import registered it");
        change_everything(&config).await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn half_a_login_or_one_that_wont_open_refuses_with_nothing_sent() {
        let dir = tempfile::tempdir().unwrap();
        let config = data(dir.path());
        let (port, seen) = login_socks(Some((USER, PASS))).await;
        let route = socks(port);
        // Half a pair: the password removed.
        egress::set(&config, &route, login(USER, PASS)).unwrap();
        Store::open(config.db_path(), config.store_config())
            .unwrap()
            .set_plugin_egress(bitmagnet::ADAPTER, Some(&route), &[], &[SOCKS5_PASSWORD])
            .unwrap();
        assert!(
            egress::shown(&config, false)
                .unwrap()
                .contains("Proxy login saved: incomplete")
        );
        assert_eq!(
            import_dial(&config).await,
            Err(Failure::Refused(route::LOGIN_UNUSABLE.into()))
        );
        // A pair whose key file is gone: refused, and no key file is
        // written in its place (an import may run beside the server, as
        // another user).
        egress::set(&config, &route, login(USER, PASS)).unwrap();
        let key = config
            .data_dir
            .join(lodestar_integrations::secret::SecretStore::KEY_FILE);
        std::fs::remove_file(&key).unwrap();
        assert_eq!(
            import_dial(&config).await,
            Err(Failure::Refused(route::LOGIN_UNUSABLE.into()))
        );
        assert!(!key.exists(), "an import created the key file");
        // One another key file can't open: refused too.
        std::fs::write(&key, b"not this install's key").unwrap();
        assert!(import_dial(&config).await.is_err());
        let seen = seen.lock().unwrap();
        assert!(seen.offered.is_empty() && seen.connected.is_empty());
    }

    /// `show` reads beside a running server, which shares the store; beside
    /// a writing import verb, which holds it, it says so plainly. `set`
    /// refuses beside the server.
    #[test]
    fn show_reads_beside_the_server_and_says_when_an_import_holds_the_store() {
        let dir = tempfile::tempdir().unwrap();
        let config = data(dir.path());
        egress::set(&config, &socks(1080), login(USER, PASS)).unwrap();
        // The server's own connection, as `serve` opens it.
        let server = Store::open(config.db_path(), config.store_config()).unwrap();
        server.count().unwrap();
        let text = egress::shown(&config, false).unwrap();
        assert!(text.contains("Proxy login saved: yes"), "{text}");
        assert!(matches!(
            egress::set(&config, &socks(1080), Change::Keep),
            Err(Failure::Refused(m)) if m.contains("stopped")
        ));
        drop(server);
        // A writing verb's exclusive hold.
        let held = open_exclusive(&config).unwrap();
        match egress::shown(&config, false) {
            Err(Failure::Refused(m)) => assert!(m.contains("import egress show"), "{m}"),
            other => panic!("{other:?}"),
        }
        drop(held);
        egress::shown(&config, false).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_login_file_others_can_read_is_refused() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("login");
        std::fs::write(&file, format!("{USER}\n{PASS}\n")).unwrap();
        for mode in [0o644, 0o640, 0o604] {
            std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode)).unwrap();
            assert_eq!(
                egress::login_from_file(&file).err(),
                Some(Failure::Refused(egress::LOGIN_FILE_OPEN.into())),
                "{mode:o}"
            );
        }
        std::fs::set_permissions(&file, std::fs::Permissions::from_mode(0o600)).unwrap();
        egress::login_from_file(&file).unwrap();
        // Not a file or a pipe (a folder, a device such as a terminal):
        // refused as such. One that can't be opened isn't named: its path
        // could be a password typed in the wrong place.
        for odd in [dir.path(), Path::new("/dev/null")] {
            assert_eq!(
                egress::login_from_file(odd).err(),
                Some(Failure::Refused(egress::LOGIN_FILE_KIND.into())),
                "{}",
                odd.display()
            );
        }
        let typed = dir.path().join("qz-typed-password");
        assert_eq!(
            egress::login_from_file(&typed).err(),
            Some(Failure::Refused(egress::LOGIN_FILE_UNREADABLE.into()))
        );
        assert!(!egress::LOGIN_FILE_UNREADABLE.contains("qz"));
    }

    #[test]
    fn the_login_is_two_lines_and_no_error_quotes_it() {
        // Distinctive values, so a message that quoted them would show.
        const N: &str = "qz-name-41";
        const W: &str = "qz-word-73";
        let ok = |t: &str| egress::read_login(t.as_bytes()).is_ok();
        assert!(ok(&format!("{N}\n{W}\n")));
        assert!(ok(&format!("{N}\n{W}")));
        assert!(ok(&format!("{N}\r\n{W}\r\n")));
        let long = "qz".repeat(128);
        for bad in [
            String::new(),
            N.to_string(),
            format!("{N}\n"),
            format!("\n{W}\n"),
            format!("{N}\n\n"),
            format!("{N}\n{W}\nqz-more\n"),
            format!("{N}\n{W}\n\n"),
            format!("{long}\n{W}\n"),
            format!("{N}\n{long}\n"),
        ] {
            let e = egress::read_login(bad.as_bytes()).err();
            let Some(Failure::Refused(m)) = &e else {
                panic!("{bad:?}: {e:?}")
            };
            assert!(!m.contains("qz"), "{m}");
        }
        // A byte-order mark (Notepad's UTF-8) isn't part of the user name.
        let marked = egress::read_login(format!("\u{feff}{N}\n{W}\n").as_bytes()).unwrap();
        let plain = egress::read_login(format!("{N}\n{W}\n").as_bytes()).unwrap();
        assert_eq!(egress::login_parts(&marked), egress::login_parts(&plain));
        // Not text: refused, and the bytes aren't quoted.
        assert!(egress::read_login(&b"qz\xff\nqz\n"[..]).is_err());
        assert_eq!(
            format!(
                "{:?}",
                egress::read_login(format!("{USER}\n{PASS}").as_bytes()).unwrap()
            ),
            "Login(…)"
        );
    }

    #[test]
    fn the_command_line_takes_no_login() {
        let set = |line: &str| match parse(line) {
            Action::Egress {
                action: egress::EgressAction::Set { route, login },
            } => (route, login),
            a => panic!("{a:?}"),
        };
        let (route, login) = set("import egress set socks5 10.0.0.1 1080 proxy --login-file -");
        assert_eq!(route, ["socks5", "10.0.0.1", "1080", "proxy"]);
        assert_eq!(login.login_file.as_deref(), Some(Path::new("-")));
        assert!(!login.no_login);
        let (route, login) = set("import egress set --no-login socks5 10.0.0.1 1080 local");
        assert_eq!(route, ["socks5", "10.0.0.1", "1080", "local"]);
        assert!(login.no_login && login.login_file.is_none());
        let (route, login) = set("import egress set direct");
        assert_eq!(route, ["direct"]);
        assert!(!login.no_login && login.login_file.is_none());
        for flag in ["--login", "--user", "--username", "--password", "--pass"] {
            let line = format!("lodestar import egress set socks5 10.0.0.1 1080 proxy {flag} x");
            assert!(
                Cli::try_parse_from(line.split_whitespace()).is_err(),
                "{flag} parsed"
            );
        }
        // A fifth route word is no hiding place for one either.
        assert!(
            Cli::try_parse_from(
                "lodestar import egress set socks5 10.0.0.1 1080 proxy secret".split_whitespace()
            )
            .is_err()
        );
    }
}

/// A command counts the approvals a start of the server would: by account,
/// for a port a saved integration names or an added companion's own.
#[test]
fn a_command_counts_the_approvals_the_server_would() {
    use lodestar_api::settings::SettingsApi;
    use lodestar_companions::guided::{self, StoredListener, StoredTarget};
    use lodestar_companions::loopback::{Account, Listener, Program};
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Mutex::new(
        Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap(),
    ));
    let mut config = Config::load(None, |_| None).unwrap();
    config.data_dir = dir.path().to_owned();
    let client = |id: &str, port: u16| {
        serde_json::json!({"id": id, "name": id, "kind": "qbittorrent",
            "url": format!("http://127.0.0.1:{port}/"),
            "username": "admin", "password": "saved-password"})
    };
    let serde_json::Value::Object(patch) = serde_json::json!({"clients": [
        client("a", 1080), client("b", 9696), client("c", 1082), client("d", 1083),
    ]}) else {
        unreachable!()
    };
    crate::settings::Registry::load(&config, store.clone())
        .unwrap()
        .patch(
            "integrations",
            lodestar_api::dto::settings::SettingsPatch(patch),
        )
        .unwrap();

    let uid = |n| Listener::Account(Account::Uid(n));
    let row = |port, l: &Listener| StoredListener::of(port, l).to_row();
    let run = Listener::Program(Program {
        path: "proxy.exe".into(),
        pid: 9,
        created: 7,
        session: 1,
    });
    let key = crate::settings::listeners::row_key;
    let id = |s: &str| lodestar_companions::CompanionId::parse(s).unwrap();
    let (prowlarr, qbt) = (id("prowlarr"), id("qbittorrent"));
    let at = |port| {
        let port = lodestar_companions::inputs::PortNumber::new(port).unwrap();
        StoredTarget::of(&lodestar_companions::adapter::Target::Loopback(port)).to_row()
    };
    let rows = [
        (key(1080), row(1080, &uid(33))),
        // No saved integration names it.
        (key(1081), row(1081, &uid(33))),
        // One run of a program isn't kept, and a row counts for its own port.
        (key(1082), row(1082, &run)),
        (key(1083), row(1080, &uid(35))),
        // A companion's own approval comes first for its port.
        (key(9696), row(9696, &uid(33))),
        (guided::target_key(&prowlarr), at(9696)),
        (guided::listener_key(&prowlarr), row(9696, &uid(34))),
        // One left behind by a companion that's gone.
        (guided::listener_key(&qbt), row(8080, &uid(36))),
    ];
    let pairs: Vec<(&str, &str)> = rows.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
    let mut s = store.lock().unwrap();
    s.update_settings_text(&pairs, &[]).unwrap();
    // The passwords saved with them stay sealed: with the key file gone, as
    // in a restored backup, it's read all the same, and none is created.
    let key_file = dir
        .path()
        .join(lodestar_integrations::secret::SecretStore::KEY_FILE);
    std::fs::remove_file(&key_file).unwrap();
    let got = proxy_guard(&config, Some(&s)).unwrap();
    assert!(!key_file.exists());
    let read = crate::settings::saved_integrations(&config, &s).unwrap();
    assert_eq!(read.clients.len(), 4);
    assert!(read.clients.iter().all(|c| c.password.is_none()));
    assert_eq!(got.approved(1080), Some(uid(33)));
    assert_eq!(got.approved(9696), Some(uid(34)));
    for port in [1081, 1082, 1083, 8080] {
        assert_eq!(got.approved(port), None, "{port}");
    }
    let none = proxy_guard(&config, None).unwrap();
    assert_eq!(none.approved(1080), None);
}
