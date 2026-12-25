//! The adapter against a real PostgreSQL 16: one database per fixture,
//! created `SQL_ASCII` as IMP-0's restore is. They run when
//! `LODESTAR_TEST_POSTGRES` names a server the tests may create databases
//! on. CI's importer job sets `LODESTAR_REQUIRE_POSTGRES` too, so there a
//! missing or unreachable server fails the tests instead of skipping them.

use std::str::FromStr;
use std::time::{Duration, Instant};

use lodestar_store::import::{
    BatchCommitted, Control, ImportBatch, ImportJob, ImportRecord, NewImportJob, Phase,
    Revalidation,
};
use lodestar_store::{Store, StoreConfig};
use tokio_postgres::{Client, NoTls};

use super::*;

const NOW: i64 = 1_700_000_000;
/// The role the importer connects as: it can log in and read, nothing more.
const READER: &str = "lodestar_test_reader";
const PASS: Decision<'static> = Decision {
    hits: &[],
    marks: 0,
    matched: None,
    core_beneath: false,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Layout {
    /// The observed 0.10.0 schema: `files_status`, `files_count`,
    /// `torrent_pieces`.
    V0_10,
    /// 0.7–0.9: `torrent_pieces`, no `files_count`.
    NoFilesCount,
    /// 0.10.0's columns without `torrent_pieces`: no piece data at all.
    NoPieces,
    /// 0.2–0.6: piece columns on `torrents`, no `files_count`.
    PieceColumns,
    /// The first schema: `single_file`, piece columns on `torrents`.
    Legacy,
}

/// The fixture tables' storage options: no autovacuum or autoanalyze
/// (X-test-blockers-1112). A test's bulk insert is over the autoanalyze
/// threshold, and an autoanalyze that lands mid-import commits a
/// transaction, which moves the cluster's snapshot that the quiescence
/// check compares, so the import is refused as not quiescent.
const NO_AUTOVACUUM: &str = "WITH (autovacuum_enabled = false, toast.autovacuum_enabled = false)";

fn ddl(layout: Layout) -> String {
    let status = match layout {
        Layout::Legacy => "single_file boolean,",
        _ => "files_status \"FilesStatus\" NOT NULL DEFAULT 'no_info',",
    };
    let count = match layout {
        Layout::V0_10 | Layout::NoPieces => "files_count integer,",
        _ => "",
    };
    let piece_cols = match layout {
        Layout::PieceColumns | Layout::Legacy => "piece_length bigint, pieces bytea,",
        _ => "",
    };
    let pieces_table = match layout {
        Layout::V0_10 | Layout::NoFilesCount => format!(
            "CREATE TABLE torrent_pieces (
                info_hash bytea NOT NULL PRIMARY KEY REFERENCES torrents ON DELETE CASCADE,
                piece_length bigint NOT NULL,
                pieces bytea NOT NULL,
                created_at timestamptz NOT NULL) {NO_AUTOVACUUM};"
        ),
        _ => String::new(),
    };
    format!(
        "CREATE TYPE \"FilesStatus\" AS ENUM ('no_info', 'single', 'multi', 'over_threshold');
         CREATE TABLE torrents (
            info_hash bytea NOT NULL PRIMARY KEY,
            name text NOT NULL,
            size bigint NOT NULL,
            private boolean NOT NULL,
            {status} {piece_cols} {count}
            created_at timestamptz NOT NULL,
            updated_at timestamptz NOT NULL) {NO_AUTOVACUUM};
         CREATE TABLE torrent_files (
            info_hash bytea NOT NULL REFERENCES torrents ON DELETE CASCADE,
            \"index\" integer NOT NULL,
            path text NOT NULL,
            size bigint NOT NULL,
            created_at timestamptz NOT NULL,
            updated_at timestamptz NOT NULL,
            PRIMARY KEY (info_hash, path),
            UNIQUE (info_hash, \"index\")) {NO_AUTOVACUUM};
         {pieces_table}"
    )
}

/// One test at a time: the quiescence check watches the cluster's next
/// transaction id, which another test's fixture writes would move.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// The admin connection string and this test's turn, or `None` to skip.
/// Panics where CI requires PostgreSQL.
async fn base() -> Option<(String, tokio::sync::MutexGuard<'static, ()>)> {
    let base = std::env::var("LODESTAR_TEST_POSTGRES").ok();
    if base.is_none() {
        assert!(
            std::env::var_os("LODESTAR_REQUIRE_POSTGRES").is_none(),
            "LODESTAR_REQUIRE_POSTGRES is set but LODESTAR_TEST_POSTGRES isn't"
        );
        eprintln!("skipped: set LODESTAR_TEST_POSTGRES to run");
    }
    Some((base?, SERIAL.lock().await))
}

async fn admin(base: &str, dbname: Option<&str>) -> Client {
    let mut cfg = tokio_postgres::Config::from_str(base).unwrap();
    if let Some(d) = dbname {
        cfg.dbname(d);
    }
    let (client, conn) = cfg
        .connect(NoTls)
        .await
        .expect("LODESTAR_TEST_POSTGRES must be reachable");
    tokio::spawn(conn);
    client
}

/// A fresh `SQL_ASCII` database, dropped first if a crashed run left it.
struct Fixture {
    base: String,
    name: String,
    db: Client,
}

impl Fixture {
    async fn new(base: &str, tag: &str, layout: Option<Layout>) -> Fixture {
        let name = format!("lodestar_imp3_{}_{tag}", std::process::id());
        let a = admin(base, None).await;
        a.batch_execute(&format!("DROP DATABASE IF EXISTS {name} WITH (FORCE)"))
            .await
            .unwrap();
        a.batch_execute(&format!(
            "CREATE DATABASE {name} ENCODING 'SQL_ASCII' LC_COLLATE 'C' LC_CTYPE 'C' \
             TEMPLATE template0"
        ))
        .await
        .unwrap();
        // Each fixture's DROP and CREATE DATABASE also counts toward the
        // shared catalog `pg_database`'s autoanalyze threshold, which the
        // tables' storage options can't reach. An autoanalyze of it
        // mid-import would move the snapshot `quiet()` compares, so it's
        // analyzed here, before the test reads anything.
        a.batch_execute("ANALYZE pg_catalog.pg_database")
            .await
            .unwrap();
        // The importer reads as a role that can only read, never as the
        // superuser the fixture writes as.
        a.batch_execute(&format!(
            "DO $$ BEGIN \
               IF NOT EXISTS (SELECT 1 FROM pg_roles WHERE rolname = '{READER}') THEN \
                 CREATE ROLE {READER} LOGIN NOSUPERUSER; \
               END IF; \
             END $$"
        ))
        .await
        .unwrap();
        let db = admin(base, Some(&name)).await;
        db.batch_execute(&format!(
            "ALTER DEFAULT PRIVILEGES IN SCHEMA public GRANT SELECT ON TABLES TO {READER}"
        ))
        .await
        .unwrap();
        if let Some(l) = layout {
            db.batch_execute(&ddl(l)).await.unwrap();
        }
        Fixture {
            base: base.into(),
            name,
            db,
        }
    }

    fn settings(&self) -> Settings {
        let cfg = tokio_postgres::Config::from_str(&self.base).unwrap();
        let host = match &cfg.get_hosts()[0] {
            tokio_postgres::config::Host::Tcp(h) => h.clone(),
            #[cfg(unix)]
            tokio_postgres::config::Host::Unix(p) => p.to_string_lossy().into_owned(),
        };
        let mut s = Settings::new(&host, &self.name, READER);
        s.port = cfg.get_ports().first().copied().unwrap_or(5432);
        s.tls = Tls::PlaintextLoopback;
        s
    }

    /// Flushes the fixture writer's table statistics, which PostgreSQL
    /// otherwise sends up to 10 s later: a late flush would read as a
    /// write mid-import. The flush runs as the session goes idle after the
    /// request, so the second statement returns after it.
    async fn settle(&self) {
        // The reader role's grants write the shared catalogs on every
        // fixture: analyzed here, as `pg_database` is in `new`, so an
        // autoanalyze of one doesn't move the snapshot mid-import.
        self.db
            .batch_execute(
                "ANALYZE pg_catalog.pg_shdepend, pg_catalog.pg_authid, \
                 pg_catalog.pg_auth_members, pg_catalog.pg_db_role_setting",
            )
            .await
            .unwrap();
        self.db
            .batch_execute("SELECT pg_stat_force_next_flush()")
            .await
            .unwrap();
        self.db.batch_execute("SELECT 1").await.unwrap();
    }

    async fn open(&self) -> Source {
        self.settle().await;
        Source::open(&self.settings()).await.unwrap()
    }

    async fn drop_db(self) {
        drop(self.db);
        admin(&self.base, None)
            .await
            .batch_execute(&format!(
                "DROP DATABASE IF EXISTS {} WITH (FORCE)",
                self.name
            ))
            .await
            .unwrap();
    }
}

/// One torrent row with its files.
struct Row {
    key: Vec<u8>,
    name: Vec<u8>,
    size: i64,
    private: bool,
    status: &'static str,
    files_count: Option<i32>,
    files: Vec<(i32, Vec<u8>, i64)>,
}

fn row(n: u8, status: &'static str, files: &[(&str, i64)]) -> Row {
    Row {
        key: vec![n; 20],
        name: format!("Torrent.{n}").into_bytes(),
        size: files.iter().map(|f| f.1).sum::<i64>().max(1),
        private: false,
        status,
        files_count: (status == "multi").then_some(files.len() as i32),
        files: files
            .iter()
            .enumerate()
            .map(|(i, (p, s))| (i as i32, p.as_bytes().to_vec(), *s))
            .collect(),
    }
}

async fn insert(db: &Client, layout: Layout, rows: &[Row]) {
    let (status_col, status_val) = match layout {
        Layout::Legacy => (
            "single_file",
            "CASE $5 WHEN 'single' THEN true WHEN 'multi' THEN false END",
        ),
        _ => ("files_status", "$5::text::\"FilesStatus\""),
    };
    let count = if matches!(layout, Layout::V0_10 | Layout::NoPieces) {
        ", files_count"
    } else {
        ""
    };
    let count_val = if count.is_empty() { "" } else { ", $6" };
    let pieces = if matches!(layout, Layout::PieceColumns | Layout::Legacy) {
        ", piece_length, pieces"
    } else {
        ""
    };
    let pieces_val = if pieces.is_empty() {
        ""
    } else {
        ", 262144, '\\x0000000000000000000000000000000000000000'::bytea"
    };
    let sql = format!(
        "INSERT INTO torrents (info_hash, name, size, private, {status_col}{count}{pieces}, \
                               created_at, updated_at) \
         VALUES ($1, convert_from($2, 'SQL_ASCII'), $3, $4, {status_val}{count_val}{pieces_val}, \
                 to_timestamp(1600000000), now())"
    );
    let stmt = db.prepare(&sql).await.unwrap();
    for r in rows {
        let mut params: Vec<&(dyn tokio_postgres::types::ToSql + Sync)> =
            vec![&r.key, &r.name, &r.size, &r.private, &r.status];
        if !count.is_empty() {
            params.push(&r.files_count);
        }
        db.execute(&stmt, &params).await.unwrap();
        for (i, path, size) in &r.files {
            db.execute(
                "INSERT INTO torrent_files VALUES ($1, $2, convert_from($3, 'SQL_ASCII'), $4, \
                 now(), now())",
                &[&r.key, i, path, size],
            )
            .await
            .unwrap();
        }
    }
    if matches!(layout, Layout::V0_10 | Layout::NoFilesCount) {
        db.batch_execute(
            "INSERT INTO torrent_pieces SELECT info_hash, 262144, \
             '\\x0000000000000000000000000000000000000000'::bytea, now() FROM torrents",
        )
        .await
        .unwrap();
    }
}

/// `n` multi-file torrents, keys 1…n big-endian, one 1-byte file each.
async fn many(db: &Client, n: i32) {
    db.batch_execute(&format!(
        "INSERT INTO torrents (info_hash, name, size, private, files_status, files_count, \
                               created_at, updated_at) \
         SELECT decode(lpad(to_hex(g), 40, '0'), 'hex'), 'T' || g, 1, false, 'multi', 1, \
                now(), now() FROM generate_series(1, {n}) g; \
         INSERT INTO torrent_files SELECT info_hash, 0, 'f', 1, now(), now() FROM torrents; \
         INSERT INTO torrent_pieces SELECT info_hash, 262144, \
                '\\x0000000000000000000000000000000000000000'::bytea, now() FROM torrents"
    ))
    .await
    .unwrap();
}

async fn all(src: &mut Source) -> Vec<Batch> {
    all_from(src, Vec::new()).await
}

async fn all_from(src: &mut Source, mut pos: Vec<u8>) -> Vec<Batch> {
    let mut out = Vec::new();
    while let Some(b) = src.read_batch(&pos, NOW).await.unwrap() {
        pos = b.position.clone();
        out.push(b);
    }
    out
}

fn torrents(batches: &[Batch]) -> Vec<&TorrentRecord> {
    batches
        .iter()
        .flat_map(|b| &b.records)
        .filter_map(|r| match r {
            Record::Torrent(t) => Some(t),
            _ => None,
        })
        .collect()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_layout_is_read() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    for (tag, layout, caps) in [
        ("v010", Layout::V0_10, (true, true, Pieces::Table)),
        (
            "nocount",
            Layout::NoFilesCount,
            (true, false, Pieces::Table),
        ),
        ("nopieces", Layout::NoPieces, (true, true, Pieces::None)),
        (
            "piececols",
            Layout::PieceColumns,
            (true, false, Pieces::Columns),
        ),
        ("legacy", Layout::Legacy, (false, false, Pieces::Columns)),
    ] {
        let fx = Fixture::new(&base, tag, Some(layout)).await;
        insert(
            &fx.db,
            layout,
            &[
                row(1, "single", &[]),
                row(2, "multi", &[("E01.mkv", 1000), ("Subs/en.srt", 2000)]),
                row(3, "no_info", &[]),
            ],
        )
        .await;
        let mut src = fx.open().await;
        let c = src.caps();
        assert_eq!(
            (c.files_status, c.files_count, c.pieces),
            caps,
            "{layout:?}"
        );
        let batches = all(&mut src).await;
        let t = torrents(&batches);
        assert_eq!(t.len(), 3, "{layout:?}");
        assert!(t[0].single_file && t[0].completeness == Completeness::ReportedComplete);
        assert_eq!(
            t[1].completeness,
            Completeness::ReportedComplete,
            "{layout:?}"
        );
        assert_eq!(
            t[1].files[1].path,
            vec![b"Subs".to_vec(), b"en.srt".to_vec()]
        );
        assert_eq!(t[2].repair, repair::MISSING_FILES);
        let pieces = if caps.2 == Pieces::None { 0 } else { 1 };
        assert_eq!(t[0].piece_count, pieces, "{layout:?}");
        // A second open of the same database is the same source.
        drop(src);
        let again = fx.open().await;
        assert_eq!(again.identity(), fx.open().await.identity());
        drop(again);
        fx.drop_db().await;
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn unsupported_schemas_are_refused_by_name() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "empty", None).await;
    let Err(Refusal::UnsupportedSchema(missing)) = Source::open(&fx.settings()).await else {
        panic!("an empty database opened")
    };
    assert!(missing.contains(&"torrents.info_hash") && missing.contains(&"torrent_files.path"));
    fx.drop_db().await;

    let fx = Fixture::new(&base, "nostatus", Some(Layout::NoPieces)).await;
    fx.db
        .batch_execute("ALTER TABLE torrents DROP COLUMN files_status")
        .await
        .unwrap();
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::UnsupportedSchema(vec!["torrents.files_status"])
    );
    fx.drop_db().await;

    let fx = Fixture::new(&base, "noindex", Some(Layout::NoPieces)).await;
    fx.db
        .batch_execute(
            "ALTER TABLE torrent_files DROP CONSTRAINT torrent_files_info_hash_index_key; \
             ALTER TABLE torrent_files DROP CONSTRAINT torrent_files_pkey",
        )
        .await
        .unwrap();
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::UnsupportedSchema(vec!["index: torrent_files(info_hash, index)"])
    );
    fx.drop_db().await;

    // A cast on the source's own enum is refused before a row is read: an
    // implicit one's function would run as our role.
    let fx = Fixture::new(&base, "casts", Some(Layout::V0_10)).await;
    for (target, value) in [("text", "'x'"), ("bool", "true")] {
        fx.db
            .batch_execute(&format!(
                "CREATE FUNCTION public.f(\"FilesStatus\") RETURNS {target} \
                 LANGUAGE sql AS 'SELECT {}'; \
                 CREATE CAST (\"FilesStatus\" AS {target}) WITH FUNCTION \
                 public.f(\"FilesStatus\") AS IMPLICIT",
                value.replace('\'', "''")
            ))
            .await
            .unwrap();
        assert_eq!(
            Source::open(&fx.settings()).await.unwrap_err(),
            catalog_refusal(),
            "{target}"
        );
        fx.db
            .batch_execute("DROP FUNCTION public.f(\"FilesStatus\") CASCADE")
            .await
            .unwrap();
    }
    fx.drop_db().await;

    // A cast added after the open, by a transaction older than the open's
    // snapshot: the next batch refuses it, and its function never runs.
    let fx = Fixture::new(&base, "latecast", Some(Layout::V0_10)).await;
    many(&fx.db, 3).await;
    fx.db
        .batch_execute(
            "UPDATE torrents SET files_status = 'single'; \
             CREATE TABLE public.ran (n int); \
             CREATE FUNCTION public.f(\"FilesStatus\") RETURNS text LANGUAGE sql \
             AS 'INSERT INTO public.ran VALUES (1) RETURNING ''single''::text'",
        )
        .await
        .unwrap();
    let mut older = admin(&base, Some(&fx.name)).await;
    let late = older.transaction().await.unwrap();
    late.batch_execute("SELECT txid_current()").await.unwrap();
    let mut src = fx.open().await;
    late.batch_execute(
        "CREATE CAST (\"FilesStatus\" AS text) WITH FUNCTION public.f(\"FilesStatus\") \
         AS IMPLICIT",
    )
    .await
    .unwrap();
    late.commit().await.unwrap();
    assert_eq!(
        src.read_batch(&[], NOW).await.unwrap_err(),
        catalog_refusal()
    );
    // The query itself can't pick the cast either: with the per-batch
    // checks out of the way, it still reads the labels and runs nothing.
    let tx = src.client.transaction().await.unwrap();
    let rows = tx
        .query(&src.torrents_first, &[&Vec::<u8>::new(), &10i64])
        .await
        .unwrap();
    assert!(rows.iter().all(|r| r.get::<_, Option<i32>>(5) == Some(1)));
    drop(tx);
    let ran: i64 = fx
        .db
        .query_one("SELECT count(*) FROM public.ran", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(ran, 0, "the source's cast function ran");
    drop(src);
    drop(older);
    fx.drop_db().await;

    // A keyset index with the source's own operator class doesn't count.
    let fx = Fixture::new(&base, "opclass", Some(Layout::NoPieces)).await;
    fx.db
        .batch_execute(
            "CREATE OPERATOR CLASS public.my_bytea_ops FOR TYPE bytea USING btree AS \
               OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, \
               FUNCTION 1 byteacmp(bytea, bytea); \
             ALTER TABLE torrents DROP CONSTRAINT torrents_pkey CASCADE; \
             CREATE UNIQUE INDEX ON torrents (info_hash public.my_bytea_ops)",
        )
        .await
        .unwrap();
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::UnsupportedSchema(vec!["unique_index: torrents.info_hash"])
    );
    fx.drop_db().await;

    // A type of the source's own that's named like a built-in doesn't pass.
    let fx = Fixture::new(&base, "domain", Some(Layout::NoPieces)).await;
    fx.db
        .batch_execute(
            "CREATE DOMAIN public.text AS pg_catalog.text; \
             ALTER TABLE torrents ALTER COLUMN name TYPE public.text",
        )
        .await
        .unwrap();
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::UnsupportedSchema(vec!["torrents.name"])
    );
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_session_is_read_only_and_bounded() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "session", Some(Layout::V0_10)).await;
    insert(&fx.db, Layout::V0_10, &[row(1, "single", &[])]).await;
    let mut s = fx.settings();
    s.statement_timeout = Duration::from_secs(2);
    fx.settle().await;
    let src = Source::open(&s).await.unwrap();
    let c = src.client();
    for (name, want) in [
        ("default_transaction_read_only", "on"),
        ("statement_timeout", "2s"),
        ("lock_timeout", "10s"),
        ("idle_in_transaction_session_timeout", "62s"),
        ("search_path", "pg_catalog"),
        ("row_security", "off"),
    ] {
        let got: String = c
            .query_one(&format!("SHOW {name}"), &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(got, want, "{name}");
    }
    for write in [
        "INSERT INTO public.torrents SELECT * FROM public.torrents",
        "DELETE FROM public.torrent_files",
        "CREATE TABLE public.x (a int)",
        "CREATE TEMP TABLE x (a int)",
    ] {
        let e = c.batch_execute(write).await.unwrap_err();
        assert_eq!(e.as_db_error().unwrap().code().code(), "25006", "{write}");
    }
    let e = c.query("SELECT pg_sleep(10)", &[]).await.unwrap_err();
    assert_eq!(map_err(e), Refusal::StatementTimeout);
    drop(src);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn tls_is_required_and_verified() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "tls", Some(Layout::V0_10)).await;
    // CI's server has no TLS: asking for it fails, never falls back.
    let mut s = fx.settings();
    s.tls = Tls::Verify { ca_file: None };
    if !s.host.starts_with('/') {
        assert_eq!(
            Source::open(&s).await.unwrap_err(),
            Refusal::Unavailable("tls_failed")
        );
    }
    // Plaintext off loopback is refused before connecting.
    let mut s = fx.settings();
    s.host = "93.184.216.34".into();
    assert_eq!(Source::open(&s).await.unwrap_err(), Refusal::TlsRequired);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn raw_bytes_and_nameless_rows_survive() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "bytes", Some(Layout::V0_10)).await;
    let mut odd = row(1, "multi", &[]);
    odd.name = vec![b'G', 0xb5, 0xc4, 0xff];
    odd.size = 5;
    odd.files_count = Some(1);
    odd.files = vec![(0, vec![b'd', 0xfe, b'/', 0xe9, b'f'], 5)];
    let mut nameless = row(2, "single", &[]);
    nameless.name = Vec::new();
    nameless.private = true;
    let mut zero = row(3, "single", &[]);
    zero.size = 0;
    insert(&fx.db, Layout::V0_10, &[odd, nameless, zero]).await;
    fx.db
        .batch_execute(
            "UPDATE torrents SET created_at = 'infinity' WHERE info_hash = '\\x0101010101010101010101010101010101010101'",
        )
        .await
        .unwrap();
    let mut src = fx.open().await;
    let batches = all(&mut src).await;
    let b = &batches[0];
    let Record::Torrent(t) = &b.records[0] else {
        panic!()
    };
    assert_eq!(t.name, vec![b'G', 0xb5, 0xc4, 0xff]);
    assert_eq!(t.files[0].path, vec![vec![b'd', 0xfe], vec![0xe9, b'f']]);
    assert_eq!(t.source_at, None);
    assert_eq!(b.findings.get(Finding::NameLossy), 1);
    assert_eq!(b.findings.get(Finding::PathLossy), 1);
    assert_eq!(b.findings.get(Finding::DateOutOfRange), 1);
    let Record::Candidate(c) = &b.records[1] else {
        panic!()
    };
    assert!(c.name.is_none() && c.private && c.size.is_some());
    let Record::Candidate(c) = &b.records[2] else {
        panic!()
    };
    assert!(c.name.is_some() && c.size.is_none());

    // Into a store: the name kept, no raw bytes for a lossy name, candidates kept.
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let job = reading_job(&mut store, &src.identity());
    assert_eq!(commit(&mut store, job.id, 1, b), "committed");
    let id = store.find(&InfoHash([1; 20])).unwrap().unwrap();
    let stored = store.torrent(id).unwrap().unwrap();
    assert!(!stored.name.is_empty(), "the name is kept");
    assert!(
        stored.name_raw.is_none(),
        "raw bytes are kept only when they decode exactly to the name"
    );
    let job = store.import_job(job.id).unwrap().unwrap();
    assert_eq!(
        (job.counters.read, job.counters.new, job.counters.candidates),
        (3, 1, 2)
    );
    drop(src);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn batches_are_bounded_by_count_and_memory() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "bounds", Some(Layout::V0_10)).await;
    many(&fx.db, 1_100).await;
    let mut src = fx.open().await;
    let sizes: Vec<usize> = all(&mut src)
        .await
        .iter()
        .map(|b| b.records.len())
        .collect();
    assert_eq!(sizes, [500, 500, 100]);
    drop(src);

    // A parent whose files are over the 8 MiB budget, between two others:
    // it's kept as a partial prefix, and the next parent's files are still
    // read after the reader skips the rest of its rows.
    let path = "p".repeat(1000) + "/f";
    let huge = "decode(lpad(to_hex(1024), 40, '0'), 'hex')";
    fx.db
        .batch_execute(&format!(
            "DELETE FROM torrents WHERE info_hash = {huge}; \
             INSERT INTO torrents (info_hash, name, size, private, files_status, files_count, \
                                   created_at, updated_at) \
             VALUES ({huge}, 'Huge', 10000, false, 'multi', 10000, now(), now()); \
             INSERT INTO torrent_files SELECT {huge}, g, '{path}' || g, 1, now(), now() \
             FROM generate_series(0, 9999) g"
        ))
        .await
        .unwrap();
    let key = |n: u16| [vec![0; 18], n.to_be_bytes().to_vec()].concat();
    let mut src = fx.open().await;
    src.set_max_parents(3);
    let b = src
        .read_batch(&position(&key(1022)), NOW)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(b.records.len(), 3);
    let Record::Torrent(t) = &b.records[1] else {
        panic!()
    };
    assert_eq!(t.completeness, Completeness::Partial);
    assert!(
        t.files.len() > 100 && t.files.len() < 10_000,
        "{}",
        t.files.len()
    );
    assert!(t.files_dropped >= 1);
    assert_eq!(b.findings.get(Finding::FilesOverLimit), 1);
    let kept: usize = t
        .files
        .iter()
        .map(|f| f.path.concat().len() + 64 + 24 * f.path.len())
        .sum();
    assert!(kept <= MAX_BATCH_BYTES);
    // Its files come in index order, as a prefix.
    assert_eq!(t.files[1].path.last().unwrap(), b"f1");
    // The parent after it still gets its files.
    for r in [&b.records[0], &b.records[2]] {
        let Record::Torrent(next) = r else { panic!() };
        assert_eq!(next.completeness, Completeness::ReportedComplete);
    }
    let rest = all_from(&mut src, b.position.clone()).await;
    assert_eq!(
        rest.iter().map(|b| b.records.len()).sum::<usize>() + b.records.len(),
        1_100 - 1022
    );
    drop(src);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_live_source_is_refused() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "live", Some(Layout::V0_10)).await;
    many(&fx.db, 10).await;
    // A writer mid-transaction: refused at open.
    let mut writer = admin(&base, Some(&fx.name)).await;
    let tx = writer.transaction().await.unwrap();
    tx.batch_execute("UPDATE torrents SET size = 2 WHERE false")
        .await
        .unwrap();
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::NotQuiescent
    );
    tx.rollback().await.unwrap();
    // A lock that holds off writes or schema changes, with nothing written.
    for mode in ["SHARE", "SHARE UPDATE EXCLUSIVE"] {
        let tx = writer.transaction().await.unwrap();
        tx.batch_execute(&format!("LOCK TABLE torrents IN {mode} MODE"))
            .await
            .unwrap();
        assert_eq!(
            Source::open(&fx.settings()).await.unwrap_err(),
            Refusal::NotQuiescent,
            "{mode}"
        );
        tx.rollback().await.unwrap();
    }

    // A write committed after the open: the next batch refuses.
    let mut src = fx.open().await;
    let b = src.read_batch(&[], NOW).await.unwrap().unwrap();
    let before = write_count(&fx.db).await;
    writer
        .batch_execute(
            "DELETE FROM torrents WHERE info_hash = '\\x000000000000000000000000000000000000000a'",
        )
        .await
        .unwrap();
    writer
        .batch_execute("SELECT pg_stat_force_next_flush()")
        .await
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(20);
    while write_count(&fx.db).await == before {
        assert!(
            Instant::now() < deadline,
            "the write never reached the statistics"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        src.read_batch(&b.position, NOW).await.unwrap_err(),
        Refusal::NotQuiescent
    );
    drop(src);
    drop(writer);
    fx.drop_db().await;
}

async fn write_count(db: &Client) -> i64 {
    db.query_one(
        "SELECT pg_stat_get_tuples_deleted('torrents'::regclass)",
        &[],
    )
    .await
    .unwrap()
    .get(0)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_resumed_job_refuses_another_database_with_the_same_name() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "resume", Some(Layout::V0_10)).await;
    many(&fx.db, 600).await;
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let mut src = fx.open().await;
    let job = reading_job(&mut store, &src.identity());
    let b1 = src.read_batch(&[], NOW).await.unwrap().unwrap();
    commit(&mut store, job.id, 1, &b1);
    let old_fingerprint = src.fingerprint;
    // A replay writes nothing.
    assert_eq!(commit(&mut store, job.id, 1, &b1), "replayed");
    drop(src);
    assert_eq!(store.interrupt_import_jobs(NOW).unwrap(), 1);

    // The same name, the same rows, but another database.
    let settings = fx.settings();
    fx.drop_db().await;
    let fx = Fixture::new(&base, "resume", Some(Layout::V0_10)).await;
    many(&fx.db, 600).await;
    assert_eq!(fx.settings().dbname, settings.dbname);
    let fresh = fx.open().await;
    // The binding is the database's and tables' OIDs, not the content.
    assert_ne!(fresh.fingerprint, old_fingerprint);
    let id = fresh.identity();
    drop(fresh);
    let job = store.import_job(job.id).unwrap().unwrap();
    let job = store
        .resume_import_job(
            job.id,
            job.revision,
            &Revalidation {
                dataset: &id.dataset,
                schema_sig: &id.schema_sig,
                credential_ok: true,
                space_ok: true,
            },
            NOW,
        )
        .unwrap();
    assert_eq!(job.control, Control::Blocked);
    assert_eq!(job.reason, Some(Reason::SourceChanged));
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_legacy_import_runs_on_the_adapter() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "legacyimport", Some(Layout::V0_10)).await;
    let mut private = row(3, "over_threshold", &[]);
    private.private = true;
    let mut bad = row(4, "single", &[]);
    bad.key = vec![9; 32];
    insert(
        &fx.db,
        Layout::V0_10,
        &[
            row(1, "single", &[]),
            row(2, "multi", &[("a", 1000), ("b/c", 2000)]),
            private,
            bad,
            row(5, "single", &[]),
        ],
    )
    .await;
    let dir = tempfile::tempdir().unwrap();
    let mut store = Store::open(dir.path().join("l.db"), StoreConfig::default()).unwrap();
    let source = store.register_source(PLUGIN_ID, "1", 0).unwrap();
    // A hash the store holds is counted as held, not stored.
    store.add_cs_hashes(&[[5; 20]], 2, 1).unwrap();
    let opts = Options {
        batch: 2,
        cursor: Some(dir.path().join("cursor")),
        limit: None,
    };
    let mut batches = 0;
    fx.settle().await;
    let report = import(&fx.settings(), &mut store, source, &opts, |_| batches += 1)
        .await
        .unwrap();
    assert_eq!(
        report,
        Report {
            read: 5,
            new: 3,
            existing: 0,
            partial: 1,
            skipped: 1,
            held: 1
        }
    );
    assert_eq!(batches, 3);
    assert!(store.find(&InfoHash([5; 20])).unwrap().is_none());
    let id = store.find(&InfoHash([3; 20])).unwrap().unwrap();
    let t = store.torrent(id).unwrap().unwrap();
    assert_ne!(t.flags & flags::PRIVATE, 0);
    assert_ne!(t.flags & flags::FILES_PARTIAL, 0);
    let again = import(&fx.settings(), &mut store, source, &opts, |_| {})
        .await
        .unwrap();
    assert_eq!(again.read, 0);
    // The cursor is bound to this database: a new one under the same name
    // is refused, not resumed past the old cursor.
    fx.drop_db().await;
    let fx = Fixture::new(&base, "legacyimport", Some(Layout::V0_10)).await;
    insert(&fx.db, Layout::V0_10, &[row(1, "single", &[])]).await;
    fx.settle().await;
    let err = import(&fx.settings(), &mut store, source, &opts, |_| {})
        .await
        .unwrap_err();
    assert!(
        matches!(err, ImportError::Source(Refusal::SourceChanged)),
        "{err}"
    );
    fx.drop_db().await;
}

fn reading_job(store: &mut Store, id: &Identity) -> ImportJob {
    let job = store
        .create_import_job(&NewImportJob {
            adapter: ADAPTER,
            adapter_ver: ADAPTER_VERSION,
            dataset: &id.dataset,
            schema_sig: &id.schema_sig,
            options: b"",
            credential: None,
            at: NOW,
        })
        .unwrap();
    let job = store
        .set_import_phase(job.id, job.revision, Phase::Ready, NOW)
        .unwrap();
    store
        .set_import_phase(job.id, job.revision, Phase::Reading, NOW)
        .unwrap()
}

/// Commits one source batch as one IMP-1 batch, the way IMP-4 will.
fn commit(store: &mut Store, job: i64, seq: u64, b: &Batch) -> &'static str {
    let source = store.register_source(ADAPTER, "1", NOW).unwrap();
    let mut preparer = store.preparer();
    let prepared: Vec<Option<Prepared>> = b
        .records
        .iter()
        .map(|r| match r {
            Record::Torrent(t) => preparer.prepare(&t.info(), None).ok(),
            _ => None,
        })
        .collect();
    let records: Vec<ImportRecord<'_>> = b
        .records
        .iter()
        .zip(&prepared)
        .map(|(r, p)| match (r, p) {
            (Record::Torrent(t), Some(p)) => ImportRecord::Torrent(t.import(p, PASS)),
            (Record::Candidate(c), _) => ImportRecord::Candidate(c.import(PASS)),
            _ => ImportRecord::Invalid,
        })
        .collect();
    match store
        .commit_import_batch(&ImportBatch {
            job,
            seq,
            position: &b.position,
            source,
            source_bytes: b.source_bytes,
            at: NOW,
            class_gen: None,
            lists_epoch: None,
            records: &records,
        })
        .unwrap()
    {
        BatchCommitted::Committed { .. } => "committed",
        BatchCommitted::Replayed { .. } => "replayed",
    }
}

/// IMP-4's driver end to end over Bitmagnet: the filter, privacy and the
/// three states, then a replay that adds nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_driver_imports_through_the_filter() {
    use crate::driver::{self, Adapter, Ended};
    use lodestar_filter::{Core, CsList, Engine, Lists, Origin, Switches};
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "driver", Some(Layout::V0_10)).await;
    let mut private = row(3, "over_threshold", &[]);
    private.private = true;
    insert(
        &fx.db,
        Layout::V0_10,
        &[
            row(1, "single", &[]),
            row(2, "multi", &[("a", 1000), ("b/c", 2000)]),
            private,
            row(4, "multi", &[("x", 5)]),
        ],
    )
    .await;
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let source = store.register_source(PLUGIN_ID, "1", NOW).unwrap();
    let mut engine = Engine::new(Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    ));
    engine.core.cs.add_hash([4; 20], Origin::Confirmed);
    let stop = std::sync::atomic::AtomicBool::new(false);
    let opts = driver::Options {
        source,
        filter: driver::Filter {
            engine: &engine,
            sealer: None,
            quarantine_secs: 3_600,
            class_gen: store.class_gen().unwrap(),
        },
        stop: &stop,
        limit: None,
        now: || NOW,
        progress: None,
        threads: 0,
        room: None,
    };
    let mut a = Adapter::Bitmagnet(fx.open().await);
    let id = reading_job(
        &mut store,
        &match &a {
            Adapter::Bitmagnet(s) => s.identity(),
            Adapter::Magnetico(_) => unreachable!(),
        },
    )
    .id;
    let r = driver::run(&mut store, id, &mut a, &opts).await.unwrap();
    assert_eq!(r.ended, Ended::Exhausted);
    let c = r.counters;
    assert_eq!((c.read, c.new, c.filtered), (4, 3, 1));
    assert!(c.conserved());
    assert!(store.find(&InfoHash([4; 20])).unwrap().is_none());
    let tid = store.find(&InfoHash([3; 20])).unwrap().unwrap();
    let q = store.import_quality(tid).unwrap().unwrap();
    assert_eq!(
        (q.completeness, q.verification, q.privacy),
        (
            Completeness::Partial,
            Verification::Unverified,
            Privacy::Private
        )
    );
    assert_ne!(
        store.torrent(tid).unwrap().unwrap().flags & flags::PRIVATE,
        0
    );
    assert_eq!(
        store.import_job(id).unwrap().unwrap().phase,
        Phase::Indexing
    );
    fx.drop_db().await;
}

/// Functions and an operator of the source's own, each plain SQL.
const OWN: &str = "\
    CREATE FUNCTION public.yes() RETURNS boolean IMMUTABLE LANGUAGE sql AS 'SELECT true'; \
    CREATE FUNCTION public.eq(int8, int8) RETURNS boolean IMMUTABLE LANGUAGE sql \
      AS 'SELECT $1 = $2'; \
    CREATE OPERATOR public.=== (LEFTARG = int8, RIGHTARG = int8, FUNCTION = public.eq)";

/// A fixture of three torrents with [`OWN`] and then `sql`, settled.
async fn with(base: &str, tag: &str, sql: &str) -> Fixture {
    let fx = Fixture::new(base, tag, Some(Layout::V0_10)).await;
    many(&fx.db, 3).await;
    fx.db.batch_execute(OWN).await.unwrap();
    fx.db.batch_execute(sql).await.unwrap();
    fx.settle().await;
    fx
}

/// A read table carrying more than plain columns and plain indexes is
/// refused at the open, naming the object; one added after the open is
/// refused at the next batch.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn read_tables_are_read_only_when_plain() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    // Each case, and a word of the name the refusal gives.
    for (tag, sql, named) in [
        (
            "partial",
            "CREATE INDEX own_partial ON torrents (size) WHERE size > 0",
            "own_partial",
        ),
        (
            "expression",
            "CREATE INDEX own_expr ON torrents ((size + 1))",
            "own_expr",
        ),
        (
            "statistic",
            "CREATE STATISTICS own_stat ON (size + 1), size FROM torrents",
            "own_stat",
        ),
        (
            "child",
            "CREATE TABLE public.own_child () INHERITS (torrents)",
            "own_child",
        ),
        (
            "rowsecurity",
            "ALTER TABLE torrents ENABLE ROW LEVEL SECURITY",
            "row security",
        ),
        (
            "policy",
            "CREATE POLICY own_policy ON torrents USING (public.yes())",
            "own_policy",
        ),
        (
            "check",
            "ALTER TABLE torrent_files ADD CONSTRAINT own_check CHECK (public.yes())",
            "own_check",
        ),
        (
            "default",
            "ALTER TABLE torrents ADD COLUMN own_col boolean DEFAULT public.yes()",
            "own_col",
        ),
        (
            "operator",
            "ALTER TABLE torrents ADD CONSTRAINT own_op CHECK (size === size)",
            "own_op",
        ),
        (
            "keysetclass",
            "CREATE FUNCTION public.cmp(bytea, bytea) RETURNS int IMMUTABLE LANGUAGE sql \
             AS 'SELECT pg_catalog.byteacmp($1, $2)'; \
             CREATE OPERATOR CLASS own_ops FOR TYPE bytea USING btree AS \
             OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, \
             FUNCTION 1 public.cmp(bytea, bytea); \
             CREATE INDEX own_keyset ON torrents (info_hash own_ops)",
            "own_keyset",
        ),
    ] {
        let fx = with(&base, tag, sql).await;
        match Source::open(&fx.settings()).await {
            Err(Refusal::UnsupportedObjects(objects)) => {
                assert!(
                    objects.iter().any(|o| o.contains(named)),
                    "{tag}: {objects:?}"
                );
            }
            other => panic!("{tag}: {other:?}"),
        }
        fx.drop_db().await;
    }

    // Every read table is a plain table.
    let fx = with(
        &base,
        "piecesview",
        "ALTER TABLE torrent_pieces RENAME TO own_pieces; \
         CREATE VIEW public.torrent_pieces AS SELECT * FROM own_pieces",
    )
    .await;
    assert_eq!(
        Source::open(&fx.settings()).await.unwrap_err(),
        Refusal::UnsupportedSchema(vec!["table: torrent_pieces"])
    );
    fx.drop_db().await;

    // A plain index of the source's own, even with an operator class of
    // its own on a column the keyset doesn't use, is read past.
    let fx = with(
        &base,
        "plainindex",
        "CREATE INDEX own_size ON torrents (size); \
         CREATE FUNCTION public.tcmp(text, text) RETURNS int IMMUTABLE LANGUAGE sql \
         AS 'SELECT pg_catalog.bttextcmp($1, $2)'; \
         CREATE OPERATOR CLASS own_text_ops FOR TYPE text USING btree AS \
         OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, \
         FUNCTION 1 public.tcmp(text, text); \
         CREATE INDEX own_name ON torrents (name own_text_ops)",
    )
    .await;
    let mut src = fx.open().await;
    assert_eq!(torrents(&all(&mut src).await).len(), 3);
    drop(src);
    fx.drop_db().await;

    // Added after the open, by a transaction older than the open's
    // snapshot: refused at the next batch.
    let fx = with(&base, "lateindex", "SELECT 1").await;
    let mut older = admin(&base, Some(&fx.name)).await;
    let late = older.transaction().await.unwrap();
    late.batch_execute("SELECT txid_current()").await.unwrap();
    let mut src = fx.open().await;
    late.batch_execute("CREATE INDEX own_late ON torrents (size) WHERE size > 0")
        .await
        .unwrap();
    late.commit().await.unwrap();
    match src.read_batch(&[], NOW).await {
        Err(Refusal::UnsupportedObjects(objects)) => {
            assert!(
                objects.iter().any(|o| o.contains("own_late")),
                "{objects:?}"
            );
        }
        other => panic!("{other:?}"),
    }
    drop(src);
    drop(older);
    fx.drop_db().await;
}

/// Objects added to `pg_catalog`, an added cast, an addition to a built-in
/// operator family, and the enum with other input or output functions are
/// refused at the open, and at the next batch when added after it.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn catalog_additions_are_refused() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    for (tag, sql) in [
        (
            "catalogfunction",
            "CREATE FUNCTION pg_catalog.lodestar_test_yes() RETURNS boolean IMMUTABLE \
             LANGUAGE sql AS 'SELECT true'",
        ),
        (
            "catalogoperator",
            "CREATE OPERATOR pg_catalog.#=# (LEFTARG = int8, RIGHTARG = int8, \
             FUNCTION = public.eq)",
        ),
        (
            "catalogtype",
            "CREATE DOMAIN pg_catalog.lodestar_test_size AS int8",
        ),
        ("cast", "CREATE CAST (int8 AS bytea) WITH INOUT"),
        (
            "familyfunction",
            "CREATE FUNCTION public.cmpn(int8, numeric) RETURNS int IMMUTABLE LANGUAGE sql \
             AS 'SELECT 0'; \
             ALTER OPERATOR FAMILY pg_catalog.integer_ops USING btree \
             ADD FUNCTION 1 (int8, numeric) public.cmpn(int8, numeric)",
        ),
        (
            "familyoperator",
            "CREATE FUNCTION public.eqn(int8, numeric) RETURNS boolean IMMUTABLE \
             LANGUAGE sql AS 'SELECT true'; \
             CREATE OPERATOR public.=== (LEFTARG = int8, RIGHTARG = numeric, \
             FUNCTION = public.eqn); \
             ALTER OPERATOR FAMILY pg_catalog.integer_ops USING btree \
             ADD OPERATOR 3 public.=== (int8, numeric)",
        ),
        (
            "enumio",
            "UPDATE pg_type SET typoutput = 'pg_catalog.anyenum_out'::regproc \
             WHERE typname = 'FilesStatus'",
        ),
        (
            "catalogfamily",
            "CREATE OPERATOR FAMILY pg_catalog.lodestar_test_family USING btree",
        ),
        (
            "catalogclass",
            "CREATE OPERATOR FAMILY public.lodestar_test_own USING btree; \
             CREATE OPERATOR CLASS pg_catalog.lodestar_test_ops FOR TYPE int8 USING btree \
             FAMILY public.lodestar_test_own AS \
             OPERATOR 1 <, OPERATOR 2 <=, OPERATOR 3 =, OPERATOR 4 >=, OPERATOR 5 >, \
             FUNCTION 1 pg_catalog.btint8cmp(int8, int8)",
        ),
        (
            "catalogcollation",
            "CREATE COLLATION pg_catalog.lodestar_test_c (locale = 'C')",
        ),
        (
            "catalogconversion",
            "CREATE CONVERSION pg_catalog.lodestar_test_conv FOR 'LATIN1' TO 'UTF8' \
             FROM pg_catalog.iso8859_1_to_utf8",
        ),
    ] {
        let fx = with(&base, tag, sql).await;
        assert_eq!(
            Source::open(&fx.settings()).await.unwrap_err(),
            catalog_refusal(),
            "{tag}"
        );
        fx.drop_db().await;
    }

    let fx = with(&base, "latecatalog", "SELECT 1").await;
    let mut older = admin(&base, Some(&fx.name)).await;
    let late = older.transaction().await.unwrap();
    late.batch_execute("SELECT txid_current()").await.unwrap();
    let mut src = fx.open().await;
    late.batch_execute(
        "CREATE FUNCTION pg_catalog.lodestar_test_yes() RETURNS boolean IMMUTABLE \
         LANGUAGE sql AS 'SELECT true'",
    )
    .await
    .unwrap();
    late.commit().await.unwrap();
    assert_eq!(
        src.read_batch(&[], NOW).await.unwrap_err(),
        catalog_refusal()
    );
    drop(src);
    drop(older);
    fx.drop_db().await;
}

/// Creates a login role with `grants` if it doesn't exist.
async fn role(db: &Client, name: &str, grants: &str) {
    db.batch_execute(&format!(
        "DO $$ BEGIN \
           IF NOT EXISTS (SELECT 1 FROM pg_catalog.pg_roles WHERE rolname = '{name}') THEN \
             CREATE ROLE {name} LOGIN NOSUPERUSER; \
           END IF; \
         END $$; {grants}"
    ))
    .await
    .unwrap();
}

/// A login as a superuser, or as a role that may run programs or read or
/// write the server's files, is refused before the schema is read.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_login_that_may_do_more_than_read_is_refused() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "superuser", Some(Layout::V0_10)).await;
    let superuser = tokio_postgres::Config::from_str(&base)
        .unwrap()
        .get_user()
        .unwrap_or("postgres")
        .to_owned();
    let mut s = fx.settings();
    s.user = superuser.clone();
    assert_eq!(Source::open(&s).await.unwrap_err(), Refusal::Superuser);
    for (name, granted) in [
        ("lodestar_test_reads", "pg_read_server_files"),
        ("lodestar_test_writes", "pg_write_server_files"),
        ("lodestar_test_runs", "pg_execute_server_program"),
    ] {
        role(&fx.db, name, &format!("GRANT {granted} TO {name}")).await;
        s.user = name.into();
        assert_eq!(
            Source::open(&s).await.unwrap_err(),
            Refusal::Superuser,
            "{name}"
        );
    }
    assert_eq!(Refusal::Superuser.label(), "superuser_role");
    assert_eq!(Refusal::Superuser.job_reason(), None);
    fx.drop_db().await;
}

/// The check reads both the role a session logged in as and the role it
/// acts as.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_role_check_reads_the_session_and_the_current_role() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "roles", Some(Layout::V0_10)).await;
    let superuser = tokio_postgres::Config::from_str(&base)
        .unwrap()
        .get_user()
        .unwrap_or("postgres")
        .to_owned();
    let member = "lodestar_test_member";
    role(&fx.db, member, &format!("GRANT {superuser} TO {member}")).await;
    let check = |user: &str, set_role: Option<&str>| {
        let (base, name, user) = (base.clone(), fx.name.clone(), user.to_owned());
        let set_role = set_role.map(str::to_owned);
        async move {
            let mut cfg = tokio_postgres::Config::from_str(&base).unwrap();
            cfg.user(&user).dbname(&name);
            let (client, conn) = cfg.connect(NoTls).await.unwrap();
            tokio::spawn(conn);
            if let Some(r) = set_role {
                client
                    .batch_execute(&format!("SET ROLE {r}"))
                    .await
                    .unwrap();
            }
            client
                .query_one(SUPERUSER_SQL, &[])
                .await
                .unwrap()
                .get::<_, bool>(0)
        }
    };
    assert!(!check(READER, None).await);
    assert!(check(&superuser, None).await);
    // Logged in as the superuser, acting as the reader.
    assert!(check(&superuser, Some(READER)).await);
    // Logged in as a role that is a member of another, acting as itself or
    // as the superuser.
    assert!(check(member, None).await);
    assert!(check(member, Some(&superuser)).await);
    fx.db
        .batch_execute(&format!("REVOKE {superuser} FROM {member}"))
        .await
        .unwrap();
    fx.drop_db().await;
}

/// A batch holds each read table in `ACCESS SHARE` mode until it ends, and
/// a table another session holds in `ACCESS EXCLUSIVE` mode is refused at
/// once.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_batch_holds_the_read_tables_until_it_ends() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = with(&base, "held", "SELECT 1").await;
    let mut src = fx.open().await;
    let other = admin(&base, Some(&fx.name)).await;
    other
        .batch_execute("SET lock_timeout = '200ms'")
        .await
        .unwrap();
    {
        let tx = src
            .client
            .build_transaction()
            .isolation_level(IsolationLevel::RepeatableRead)
            .read_only(true)
            .start()
            .await
            .unwrap();
        lock(&tx).await.unwrap();
        for t in TABLES {
            let e = other
                .batch_execute(&format!("ALTER TABLE public.{t} RENAME TO own_renamed"))
                .await
                .unwrap_err();
            assert_eq!(
                e.code(),
                Some(&tokio_postgres::error::SqlState::LOCK_NOT_AVAILABLE),
                "{t}"
            );
        }
        tx.rollback().await.unwrap();
    }
    let mut holder = admin(&base, Some(&fx.name)).await;
    let held = holder.transaction().await.unwrap();
    held.batch_execute("LOCK TABLE public.torrent_files IN ACCESS EXCLUSIVE MODE")
        .await
        .unwrap();
    assert_eq!(
        src.read_batch(&[], NOW).await.unwrap_err(),
        Refusal::NotQuiescent
    );
    held.rollback().await.unwrap();
    drop(src);
    drop(other);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_estimate_is_none_until_analysed_then_the_count() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "estimate", Some(Layout::V0_10)).await;
    many(&fx.db, 1_100).await;
    let src = fx.open().await;
    assert_eq!(src.estimate_rows().await, Ok(None));
    drop(src);
    fx.db.batch_execute("ANALYZE torrents").await.unwrap();
    let src = fx.open().await;
    assert_eq!(src.estimate_rows().await, Ok(Some(1_100)));
    drop(src);
    fx.drop_db().await;
}

/// Reads a 100k-torrent source, three files each, batch by batch, and
/// prints the time: the decisions file's measurement.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "a measurement: run in release, see the decisions file"]
async fn read_throughput_on_a_100k_source() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "throughput", Some(Layout::V0_10)).await;
    fx.db
        .batch_execute(
            "INSERT INTO torrents (info_hash, name, size, private, files_status, files_count, \
                                   created_at, updated_at) \
             SELECT decode(lpad(to_hex(g), 40, '0'), 'hex'), \
                    'Some.Show.S01E' || (g % 24) || '.1080p.WEB.h264-GROUP ' || g, \
                    1050900, false, 'multi', 3, now(), now() \
             FROM generate_series(1, 100000) g; \
             INSERT INTO torrent_files SELECT info_hash, i, p, s, now(), now() FROM torrents, \
                 (VALUES (0, 'Show/ep.mkv', 1000000), (1, 'Show/ep.nfo', 900), \
                         (2, 'Show/Sample/s.mkv', 50000)) AS f(i, p, s); \
             INSERT INTO torrent_pieces SELECT info_hash, 262144, \
                    '\\x0000000000000000000000000000000000000000'::bytea, now() FROM torrents; \
             ANALYZE",
        )
        .await
        .unwrap();
    let mut src = fx.open().await;
    let started = Instant::now();
    let batches = all(&mut src).await;
    let took = started.elapsed();
    let n: usize = batches.iter().map(|b| b.records.len()).sum();
    assert_eq!(n, 100_000);
    eprintln!(
        "read {n} torrents in {} batches: {:.2} s, {:.0} a second",
        batches.len(),
        took.as_secs_f64(),
        n as f64 / took.as_secs_f64()
    );
    drop(src);
    fx.drop_db().await;
}

/// What [`Relay`] does to the server's messages.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Rewrite {
    /// Passes everything through.
    Pass,
    /// Ends the connection at the next message.
    End,
    /// Holds every message from this point.
    Hold,
    /// Sends this value (its bits) in place of a `float8` result.
    Float(u64),
    /// Describes a `float8` result as `text`.
    FloatAsText,
}

/// PostgreSQL's type OIDs for `float8` and `text`.
const FLOAT8: u32 = 701;
const TEXT: u32 = 25;

/// Where a one-field row description keeps the field's type OID.
fn one_field_type_at(body: &[u8]) -> Option<usize> {
    if body.len() < 2 || i16::from_be_bytes([body[0], body[1]]) != 1 {
        return None;
    }
    let name_end = 2 + body[2..].iter().position(|b| *b == 0)?;
    Some(name_end + 1 + 4 + 2)
}

/// A relay between the reader and the fixture's server on 127.0.0.1 that
/// can hold, end or rewrite what the server sends.
struct Relay {
    port: u16,
    rewrite: Arc<std::sync::Mutex<Rewrite>>,
}

impl Relay {
    async fn new(upstream: u16) -> Relay {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let rewrite = Arc::new(std::sync::Mutex::new(Rewrite::Pass));
        let shared = rewrite.clone();
        tokio::spawn(async move {
            while let Ok((client, _)) = listener.accept().await {
                let server = tokio::net::TcpStream::connect(("127.0.0.1", upstream))
                    .await
                    .unwrap();
                // Each message as it comes, as with a direct connection.
                client.set_nodelay(true).unwrap();
                server.set_nodelay(true).unwrap();
                let (mut cr, mut cw) = client.into_split();
                let (mut sr, mut sw) = server.into_split();
                tokio::spawn(async move { tokio::io::copy(&mut cr, &mut sw).await });
                let rewrite = shared.clone();
                tokio::spawn(async move {
                    loop {
                        let mut head = [0u8; 5];
                        if sr.read_exact(&mut head).await.is_err() {
                            return;
                        }
                        let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
                        let mut body = vec![0; len - 4];
                        if sr.read_exact(&mut body).await.is_err() {
                            return;
                        }
                        let mode = *rewrite.lock().unwrap();
                        let out = rewrite_message(mode, head[0], body);
                        if mode == Rewrite::End {
                            return;
                        }
                        if mode == Rewrite::Hold {
                            // The reader's own deadline ends the wait.
                            let mut rest = Vec::new();
                            let _ = sr.read_to_end(&mut rest).await;
                            return;
                        }
                        if cw.write_all(&out).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        Relay { port, rewrite }
    }

    fn set(&self, r: Rewrite) {
        *self.rewrite.lock().unwrap() = r;
    }
}

fn frame(tag: u8, body: &[u8]) -> Vec<u8> {
    let mut m = vec![tag];
    m.extend_from_slice(&(body.len() as u32 + 4).to_be_bytes());
    m.extend_from_slice(body);
    m
}

/// A data row's columns: `None` for NULL.
fn columns(body: &[u8]) -> Vec<Option<Vec<u8>>> {
    let n = i16::from_be_bytes([body[0], body[1]]) as usize;
    let mut at = 2;
    (0..n)
        .map(|_| {
            let len = i32::from_be_bytes(body[at..at + 4].try_into().unwrap());
            at += 4;
            (len >= 0).then(|| {
                let v = body[at..at + len as usize].to_vec();
                at += len as usize;
                v
            })
        })
        .collect()
}

fn data_row(cols: &[Option<Vec<u8>>]) -> Vec<u8> {
    let mut body = (cols.len() as i16).to_be_bytes().to_vec();
    for c in cols {
        match c {
            Some(v) => {
                body.extend_from_slice(&(v.len() as i32).to_be_bytes());
                body.extend_from_slice(v);
            }
            None => body.extend_from_slice(&(-1i32).to_be_bytes()),
        }
    }
    frame(b'D', &body)
}

/// The message, rewritten as `mode` says.
fn rewrite_message(mode: Rewrite, tag: u8, body: Vec<u8>) -> Vec<u8> {
    let cols = if tag == b'D' {
        columns(&body)
    } else {
        Vec::new()
    };
    let original = frame(tag, &body);
    match (mode, tag) {
        (Rewrite::FloatAsText, b'T') => {
            let mut body = body;
            if let Some(at) = one_field_type_at(&body)
                && body[at..at + 4] == FLOAT8.to_be_bytes()
            {
                body[at..at + 4].copy_from_slice(&TEXT.to_be_bytes());
            }
            return frame(tag, &body);
        }
        (Rewrite::Float(bits), b'D')
            if cols.len() == 1 && matches!(&cols[0], Some(v) if v.len() == 8) =>
        {
            return data_row(&[Some(bits.to_be_bytes().to_vec())]);
        }
        _ => {}
    }
    original
}

/// The fixture's settings, through a relay.
fn via(fx: &Fixture, relay: &Relay) -> Settings {
    let mut s = fx.settings();
    s.host = "127.0.0.1".into();
    s.port = relay.port;
    s.statement_timeout = Duration::from_secs(1);
    s
}

async fn relay_for(fx: &Fixture) -> Relay {
    let port = fx.settings().port;
    Relay::new(port).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_the_query_allows_is_read_whole() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "relay", Some(Layout::V0_10)).await;
    // Three files each, so a batch's files take more than one round trip.
    fx.db
        .batch_execute(
            "INSERT INTO torrents (info_hash, name, size, private, files_status, files_count, \
                                   created_at, updated_at) \
             SELECT decode(lpad(to_hex(g), 40, '0'), 'hex'), 'T' || g, 3, false, 'multi', \
                    3, now(), now() FROM generate_series(1, 1200) g; \
             INSERT INTO torrent_files SELECT info_hash, i, 'f' || i, 1, now(), now() \
             FROM torrents, generate_series(0, 2) i; \
             INSERT INTO torrent_pieces SELECT info_hash, 262144, \
                    '\\x0000000000000000000000000000000000000000'::bytea, now() FROM torrents",
        )
        .await
        .unwrap();
    fx.settle().await;
    let relay = relay_for(&fx).await;

    // Through the relay, the source reads whole, batch by batch, each
    // batch moving the cursor, as it reads directly.
    let mut src = Source::open(&via(&fx, &relay)).await.unwrap();
    let batches = all(&mut src).await;
    drop(src);
    let mut direct = fx.open().await;
    let want = all(&mut direct).await;
    drop(direct);
    assert_eq!(
        batches.iter().map(|b| b.records.len()).collect::<Vec<_>>(),
        [500, 500, 200]
    );
    let positions: Vec<&Vec<u8>> = batches.iter().map(|b| &b.position).collect();
    assert!(positions.windows(2).all(|w| w[0] < w[1]));
    assert_eq!(
        positions,
        want.iter().map(|b| &b.position).collect::<Vec<_>>()
    );
    let read = torrents(&batches);
    assert_eq!(read.len(), 1_200);
    assert!(read.iter().all(|t| t.files.len() == 3));
    assert_eq!(read, torrents(&want));

    // A reply that ends part-way, or is held past the batch's deadline,
    // reads nothing; the next run carries on from the cursor.
    relay.set(Rewrite::Pass);
    let mut src = Source::open(&via(&fx, &relay)).await.unwrap();
    let first = src.read_batch(&[], NOW).await.unwrap().unwrap();
    for (rewrite, want) in [
        (Rewrite::End, Refusal::Unavailable("connection_lost")),
        (Rewrite::Hold, Refusal::StatementTimeout),
    ] {
        relay.set(Rewrite::Pass);
        let mut src = Source::open(&via(&fx, &relay)).await.unwrap();
        relay.set(rewrite);
        let r = src.read_batch(&first.position, NOW).await;
        assert_eq!(r.map(|_| ()), Err(want), "{rewrite:?}");
        drop(src);
    }
    drop(src);
    relay.set(Rewrite::Pass);
    let mut src = Source::open(&via(&fx, &relay)).await.unwrap();
    let rest = all_from(&mut src, first.position.clone()).await;
    assert_eq!(
        rest.iter().map(|b| b.records.len()).sum::<usize>() + first.records.len(),
        1_200
    );
    drop(src);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_row_estimate_reads_only_a_finite_count_in_time() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "estimate_relay", Some(Layout::V0_10)).await;
    many(&fx.db, 10).await;
    fx.db.batch_execute("ANALYZE torrents").await.unwrap();
    fx.settle().await;
    let relay = relay_for(&fx).await;
    for (rewrite, want) in [
        (Rewrite::Pass, Ok(Some(10))),
        (Rewrite::Float(f64::NAN.to_bits()), Ok(None)),
        (Rewrite::Float(f64::INFINITY.to_bits()), Ok(None)),
        (Rewrite::Float((-5.0f64).to_bits()), Ok(None)),
        (Rewrite::Float(7.0f64.to_bits()), Ok(Some(7))),
        (
            Rewrite::FloatAsText,
            Err(Refusal::Unavailable("read_failed")),
        ),
        (Rewrite::Hold, Err(Refusal::StatementTimeout)),
    ] {
        relay.set(Rewrite::Pass);
        let src = Source::open(&via(&fx, &relay)).await.unwrap();
        relay.set(rewrite);
        // The reader's own bound is the 1 s statement timeout; the test's
        // deadline is far past it.
        let got = tokio::time::timeout(Duration::from_secs(10), src.estimate_rows())
            .await
            .expect("the estimate ends within its statement timeout");
        assert_eq!(got, want, "{rewrite:?}");
        drop(src);
    }
    relay.set(Rewrite::Pass);
    fx.drop_db().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_capped_query_takes_at_most_its_cap() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let db = admin(&base, None).await;
    let sql = "SELECT g FROM pg_catalog.generate_series(1, $1) g";
    for (n, cap, ok) in [
        (0, 0, true),
        (5, 5, true),
        (6, 5, false),
        (2_001, 2_000, false),
    ] {
        let r = query_capped(&db, sql, &[&(n as i32)], cap).await;
        match r {
            Ok(rows) => {
                assert!(ok, "{n} rows, cap {cap}");
                assert_eq!(rows.len(), n);
            }
            Err(e) => {
                assert!(!ok, "{n} rows, cap {cap}: {e:?}");
                assert_eq!(e, Refusal::UnexpectedReply);
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_reply_over_the_step_budget_stops_the_connection() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "budget", Some(Layout::V0_10)).await;
    let src = fx.open().await;
    src.meter.allow(1_000);
    let r = query_capped(src.client(), "SELECT pg_catalog.repeat('x', 5000)", &[], 1).await;
    assert_eq!(
        metered(&src.meter, r.map(|_| ())),
        Err(Refusal::UnexpectedReply)
    );
    drop(src);
    // A fresh connection reads the source as usual.
    let mut src = fx.open().await;
    assert!(all(&mut src).await.is_empty());
    drop(src);
    fx.drop_db().await;
}

/// Writes the server's `pg_hba.conf` and has it read again.
async fn write_hba(db: &Client, text: &str) {
    let id: u32 = db
        .query_one("SELECT lo_from_bytea(0, $1)", &[&text.as_bytes()])
        .await
        .unwrap()
        .get(0);
    db.query_one(
        "SELECT lo_export($1, current_setting('hba_file')), lo_unlink($1)",
        &[&id],
    )
    .await
    .unwrap();
    db.batch_execute("SELECT pg_reload_conf()").await.unwrap();
}

/// Without TLS a real server signs Lodestar in with SCRAM, and with MD5 or
/// clear text it's refused with what to change.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_tls_scram_signs_in_and_md5_is_refused() {
    let Some((base, _serial)) = base().await else {
        return;
    };
    let fx = Fixture::new(&base, "signin", Some(Layout::V0_10)).await;
    let before: String = fx
        .db
        .query_one("SELECT pg_read_file(current_setting('hba_file'))", &[])
        .await
        .unwrap()
        .get(0);
    let mut rules = String::new();
    let scram = "scram-sha-256";
    for (name, method, stored, rounds) in [
        ("lodestar_test_scram", scram, scram, 4_096),
        ("lodestar_test_md5", "md5", "md5", 4_096),
        // An md5 rule asks for SCRAM when that's what is stored.
        ("lodestar_test_md5_rule", "md5", scram, 4_096),
        ("lodestar_test_clear", "password", scram, 4_096),
        ("lodestar_test_most", scram, scram, 100_000),
        ("lodestar_test_too_many", scram, scram, 100_001),
    ] {
        rules += &format!("local all {name} {method}\nhost all {name} all {method}\n");
        role(&fx.db, name, "").await;
        fx.db
            .batch_execute(&format!(
                "SET password_encryption = '{stored}'; SET scram_iterations = {rounds}; \
                 ALTER ROLE {name} PASSWORD 'right'"
            ))
            .await
            .unwrap();
    }
    write_hba(&fx.db, &format!("{rules}{before}")).await;
    let base_settings = fx.settings();
    let connect = |user: &str, password: &str| {
        let mut s = base_settings.clone();
        s.user = user.into();
        s.password = Some(Password::new(password.into()));
        async move {
            // Until the server has read the rules, it asks for nothing.
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                match conn::connect(&s).await {
                    Err(Refusal::SignIn(SignInRefusal::NotAsked)) if Instant::now() < deadline => {
                        tokio::time::sleep(Duration::from_millis(50)).await;
                    }
                    r => return r,
                }
            }
        }
    };
    let mut got = Vec::new();
    for (user, password) in [
        ("lodestar_test_scram", "right"),
        ("lodestar_test_scram", "wrong"),
        ("lodestar_test_md5_rule", "right"),
        ("lodestar_test_md5", "right"),
        ("lodestar_test_clear", "right"),
        ("lodestar_test_most", "right"),
        ("lodestar_test_too_many", "right"),
    ] {
        got.push(match connect(user, password).await {
            Ok((client, _)) => {
                let who = client.query_one("SELECT session_user::text", &[]).await;
                Ok(who.unwrap().get::<_, String>(0))
            }
            Err(e) => Err(e),
        });
    }
    // Put back before anything can fail.
    write_hba(&fx.db, &before).await;
    assert_eq!(
        got,
        [
            Ok("lodestar_test_scram".to_owned()),
            Err(Refusal::Unavailable("auth_failed")),
            Ok("lodestar_test_md5_rule".to_owned()),
            Err(Refusal::SignIn(SignInRefusal::Md5)),
            Err(Refusal::SignIn(SignInRefusal::ClearText)),
            Ok("lodestar_test_most".to_owned()),
            Err(Refusal::SignIn(SignInRefusal::Rounds)),
        ]
    );
    let text = got[3].as_ref().unwrap_err().to_string();
    assert!(text.contains("password_encryption"), "{text}");
    fx.drop_db().await;
}
