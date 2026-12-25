//! Unit and property tests for the parts with no I/O: the row-to-record
//! mapping, positions, the legacy cursor and the connection settings.

use std::time::Duration;

use std::sync::Arc;

use proptest::prelude::*;
use rustls::pki_types::CertificateDer;
use rustls::pki_types::pem::PemObject;

use super::conn::{Target, session_sql, target_with};
use super::*;

const NOW: i64 = 1_700_000_000;

/// [`conn::target`], resolving a local name with the system's resolver,
/// blocking.
fn target(s: &Settings) -> Result<Target, Refusal> {
    use std::net::ToSocketAddrs;
    target_with(s, |host, port| {
        Ok((host, port).to_socket_addrs()?.map(|a| a.ip()).collect())
    })
}

fn torrent(status: Status) -> RawTorrent {
    RawTorrent {
        key: vec![7; 20],
        name: Bytes::Value(b"Some.Show.S01".to_vec()),
        size: Some(3000),
        private: Some(false),
        status,
        files_count: None,
        piece_length: Some(1 << 18),
        pieces_len: Some(20),
        created_at: Some(1_600_000_000),
    }
}

fn f(index: i32, path: &[u8], size: i64) -> RawFile {
    RawFile {
        index: Some(index),
        path: Bytes::Value(path.to_vec()),
        size: Some(size),
    }
}

fn norm(row: &RawTorrent, files: &[RawFile]) -> (Record, Findings) {
    let mut findings = Findings::default();
    let r = Normaliser { now: NOW }.torrent(row, files, 0, &mut findings);
    (r, findings)
}

fn torrent_of(r: Record) -> TorrentRecord {
    match r {
        Record::Torrent(t) => t,
        other => panic!("not a torrent: {other:?}"),
    }
}

#[test]
fn a_multi_file_torrent_is_complete_in_index_order() {
    let mut row = torrent(Status::Multi);
    row.files_count = Some(2);
    let (r, findings) = norm(&row, &[f(0, b"E01.mkv", 1000), f(1, b"Subs/E01.srt", 2000)]);
    let t = torrent_of(r);
    assert_eq!(t.completeness, Completeness::ReportedComplete);
    assert_eq!((t.repair, t.files_dropped, t.single_file), (0, 0, false));
    assert_eq!(t.files[1].path, vec![b"Subs".to_vec(), b"E01.srt".to_vec()]);
    assert_eq!((t.piece_len, t.piece_count), (1 << 18, 1));
    assert_eq!(findings, Findings::default());
    let info = t.info();
    assert_eq!((info.total_size, info.piece_count), (3000, 1));
}

#[test]
fn single_is_claimed_only_without_file_rows() {
    let (r, _) = norm(&torrent(Status::Single), &[]);
    let t = torrent_of(r);
    assert!(t.single_file && t.completeness == Completeness::ReportedComplete);
    assert_eq!(t.files.len(), 1);
    assert_eq!(t.files[0].path, vec![b"Some.Show.S01".to_vec()]);
    assert!(t.info().single_file);

    let (r, findings) = norm(&torrent(Status::Single), &[f(0, b"x", 3000)]);
    let t = torrent_of(r);
    assert!(!t.single_file);
    assert_eq!(t.completeness, Completeness::Partial);
    assert_eq!(findings.get(Finding::StatusMismatch), 1);
}

#[test]
fn incomplete_statuses_and_lists_are_partial() {
    for (status, finding) in [
        (Status::OverThreshold, Finding::OverThreshold),
        (Status::NoInfo, Finding::NoInfo),
    ] {
        let (r, findings) = norm(&torrent(status), &[]);
        let t = torrent_of(r);
        assert_eq!(t.completeness, Completeness::Partial);
        assert_eq!(t.repair, repair::MISSING_FILES);
        assert_eq!(findings.get(finding), 1);
        let (r, _) = norm(&torrent(status), &[f(0, b"a", 3000)]);
        assert_eq!(torrent_of(r).repair, repair::INCONSISTENT_FILES);
    }
    // Multi with no rows, a gap in the indexes, too few rows for
    // files_count, and sizes that don't add up.
    let (r, findings) = norm(&torrent(Status::Multi), &[]);
    assert_eq!(torrent_of(r).repair, repair::MISSING_FILES);
    assert_eq!(findings.get(Finding::NoFiles), 1);
    let (r, findings) = norm(
        &torrent(Status::Multi),
        &[f(0, b"a", 1000), f(2, b"b", 2000)],
    );
    assert_eq!(torrent_of(r).repair, repair::INCONSISTENT_FILES);
    assert_eq!(findings.get(Finding::FilesIncomplete), 1);
    let mut row = torrent(Status::Multi);
    row.files_count = Some(3);
    let (r, findings) = norm(&row, &[f(0, b"a", 1000), f(1, b"b", 2000)]);
    assert_eq!(torrent_of(r).completeness, Completeness::Partial);
    assert_eq!(findings.get(Finding::FilesIncomplete), 1);
    let (r, findings) = norm(&torrent(Status::Multi), &[f(0, b"a", 1)]);
    assert_eq!(torrent_of(r).completeness, Completeness::Partial);
    assert_eq!(findings.get(Finding::SizeMismatch), 1);
}

#[test]
fn malformed_file_rows_are_dropped_never_the_parent() {
    let bad = [
        f(0, b"", 1),
        f(0, b"/a", 1),
        f(0, b"a//b", 1),
        f(0, b"a/", 1),
        f(0, b"a\0b", 1),
        f(0, b"a", -1),
        RawFile {
            index: None,
            path: Bytes::Value(b"a".to_vec()),
            size: Some(1),
        },
        RawFile {
            index: Some(0),
            path: Bytes::TooLong(5000),
            size: Some(1),
        },
        RawFile {
            index: Some(0),
            path: Bytes::Null,
            size: Some(1),
        },
        RawFile {
            index: Some(0),
            path: Bytes::Value(b"a".to_vec()),
            size: None,
        },
        f(0, &b"a/".repeat(65)[..129], 1),
    ];
    for b in &bad {
        let (r, findings) = norm(&torrent(Status::Multi), &[b.clone(), f(1, b"ok", 3000)]);
        let t = torrent_of(r);
        assert_eq!(t.files.len(), 1, "{b:?}");
        assert_eq!(t.files_dropped, 1);
        assert_eq!(t.repair, repair::INCONSISTENT_FILES);
        assert_eq!(findings.get(Finding::FileMalformed), 1);
    }
    // `.` and `..` stay bytes.
    let (r, _) = norm(&torrent(Status::Multi), &[f(0, b"../x", 3000)]);
    assert_eq!(
        torrent_of(r).files[0].path,
        vec![b"..".to_vec(), b"x".to_vec()]
    );
}

#[test]
fn raw_bytes_are_kept_and_flagged() {
    let mut row = torrent(Status::Multi);
    row.name = Bytes::Value(vec![b'n', 0xff, 0xfe]);
    let (r, findings) = norm(&row, &[f(0, &[b'd', 0xc0, b'/', b'f'], 3000)]);
    let t = torrent_of(r);
    assert_eq!(t.name, vec![b'n', 0xff, 0xfe]);
    assert_eq!(t.files[0].path, vec![vec![b'd', 0xc0], b"f".to_vec()]);
    assert_eq!(findings.get(Finding::NameLossy), 1);
    assert_eq!(findings.get(Finding::PathLossy), 1);
    assert_eq!(t.info().name.raw, vec![b'n', 0xff, 0xfe]);
}

#[test]
fn rows_missing_a_name_or_size_are_kept_as_candidates() {
    for (name, size, finding) in [
        (Bytes::Value(Vec::new()), Some(5), Finding::MissingName),
        (Bytes::Null, Some(5), Finding::MissingName),
        (Bytes::TooLong(5000), Some(5), Finding::NameOverLimit),
        (
            Bytes::Value(vec![b'a'; 4097]),
            Some(5),
            Finding::NameOverLimit,
        ),
        (Bytes::Value(b"a".to_vec()), Some(0), Finding::MissingSize),
        (Bytes::Value(b"a".to_vec()), Some(-1), Finding::MissingSize),
        (Bytes::Value(b"a".to_vec()), None, Finding::MissingSize),
    ] {
        let mut row = torrent(Status::Multi);
        row.private = Some(true);
        row.name = name;
        row.size = size;
        let (r, findings) = norm(&row, &[f(0, b"a", 1)]);
        let Record::Candidate(c) = r else {
            panic!("{r:?}")
        };
        assert!(c.private);
        assert_eq!(findings.get(finding), 1);
        assert_eq!(
            c.import(Decision {
                hits: &[],
                marks: 0,
                matched: None,
                core_beneath: false,
            })
            .privacy,
            Privacy::Private
        );
    }
}

#[test]
fn bad_hashes_dates_and_pieces() {
    for key in [vec![], vec![1; 19], vec![1; 32], vec![0; 20]] {
        let mut row = torrent(Status::Single);
        row.key = key;
        let (r, findings) = norm(&row, &[]);
        assert_eq!(r, Record::Invalid(Finding::BadHash));
        assert_eq!(findings.get(Finding::BadHash), 1);
    }
    for date in [
        None,
        Some(0),
        Some(MIN_DATE - 1),
        Some(NOW + FUTURE_SLACK + 1),
    ] {
        let mut row = torrent(Status::Single);
        row.created_at = date;
        let (r, findings) = norm(&row, &[]);
        assert_eq!(torrent_of(r).source_at, None);
        assert_eq!(findings.get(Finding::DateOutOfRange), 1);
    }
    for (len, bytes) in [
        (Some(0), Some(20)),
        (Some(1 << 18), Some(21)),
        (Some(1 << 18), Some(40)),
        (Some(-5), Some(20)),
        (Some(1 << 18), None),
    ] {
        let mut row = torrent(Status::Single);
        row.piece_length = len;
        row.pieces_len = bytes;
        let (r, findings) = norm(&row, &[]);
        let t = torrent_of(r);
        assert_eq!((t.piece_len, t.piece_count), (0, 0));
        assert_eq!(findings.get(Finding::PiecesMalformed), 1);
    }
}

#[test]
fn privacy_is_private_only_when_true() {
    for (p, want) in [
        (Some(true), Privacy::Private),
        (Some(false), Privacy::Unknown),
        (None, Privacy::Unknown),
    ] {
        let mut row = torrent(Status::Single);
        row.private = p;
        let t = torrent_of(norm(&row, &[]).0);
        assert_eq!(privacy(t.private), want);
        assert_eq!(t.info().private, want == Privacy::Private);
    }
}

#[test]
fn positions_round_trip_and_refuse_others() {
    assert_eq!(parse_position(&[]).unwrap(), None);
    let p = position(&[3; 20]);
    assert_eq!(parse_position(&p).unwrap(), Some(&[3u8; 20][..]));
    assert_eq!(parse_position(&position(&[])).unwrap(), Some(&[][..]));
    assert_eq!(parse_position(&[2, 1]), Err(Refusal::BadPosition));
    assert_eq!(
        parse_position(&position(&[1; MAX_KEY + 1])),
        Err(Refusal::BadPosition)
    );
    assert!(
        position(&[1; MAX_KEY]).len() <= 512,
        "IMP-1's position limit"
    );
}

#[test]
fn cursors_are_bound_to_their_dataset() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("cursor");
    let (a, b) = ([1u8; 32], [2u8; 32]);
    assert_eq!(read_cursor(&path, &a).unwrap(), Vec::<u8>::new());
    write_cursor(&path, &a, &position(&[9; 20])).unwrap();
    assert_eq!(read_cursor(&path, &a).unwrap(), position(&[9; 20]));
    // Another database's cursor never resumes this one.
    assert!(matches!(
        read_cursor(&path, &b),
        Err(ImportError::Source(Refusal::SourceChanged))
    ));
    // A pre-IMP-3 cursor (a bare hash) and junk aren't trusted.
    for bad in [
        "07".repeat(20),
        "zz".into(),
        format!("{CURSOR_TAG} {} 02", hex(&a)),
    ] {
        std::fs::write(&path, &bad).unwrap();
        assert!(read_cursor(&path, &a).is_err(), "{bad}");
    }
}

#[test]
fn debug_prints_no_content() {
    let mut row = torrent(Status::Multi);
    row.name = Bytes::Value(b"secret-name".to_vec());
    row.key = vec![0xab; 20];
    let file = f(0, b"secret/path", 4242);
    let (r, findings) = norm(&row, std::slice::from_ref(&file));
    let b = Batch {
        records: vec![r.clone()],
        position: position(&row.key),
        source_bytes: 1,
        findings,
    };
    let mut s = Settings::new("db.example", "bm", "reader");
    s.password = Some(Password::new(b"hunter2-pw".to_vec()));
    let text = format!("{row:?} {file:?} {r:?} {b:?} {s:?}");
    for leak in ["secret", "4242", "171", "hunter2", "3000", "1600000000"] {
        assert!(!text.contains(leak), "{leak} in {text}");
    }
}

#[test]
fn passwords_come_from_a_bounded_file() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("pw");
    std::fs::write(&path, b"pw\r\n").unwrap();
    assert_eq!(&Password::from_file(&path).unwrap().0[..], b"pw");
    std::fs::write(&path, b"\n").unwrap();
    assert!(Password::from_file(&path).is_err());
    std::fs::write(&path, vec![b'a'; 4097]).unwrap();
    assert!(Password::from_file(&path).is_err());
    assert!(Password::from_file(&dir.path().join("none")).is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(password_file_warning(&path).is_some());
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        assert!(password_file_warning(&path).is_none());
    }
}

#[test]
fn plaintext_is_refused_off_loopback_before_any_io() {
    let plain = |host: &str| {
        let mut s = Settings::new(host, "bitmagnet", "reader");
        s.tls = Tls::PlaintextLoopback;
        target(&s)
    };
    for host in [
        "93.184.216.34",
        "db.example.invalid",
        "[2606:4700::1111]",
        "10.0.0.1",
    ] {
        assert_eq!(plain(host), Err(Refusal::TlsRequired), "{host}");
    }
    assert_eq!(
        plain("127.0.0.1"),
        Ok(Target::Loopback(vec!["127.0.0.1".parse().unwrap()]))
    );
    assert_eq!(
        plain("[::1]"),
        Ok(Target::Loopback(vec!["::1".parse().unwrap()]))
    );
    assert_eq!(
        plain("/var/run/postgresql"),
        Ok(Target::Socket("/var/run/postgresql".into()))
    );
    // TLS is fine anywhere but a socket, and the default.
    assert_eq!(
        target(&Settings::new("db.example.invalid", "bitmagnet", "reader")),
        Ok(Target::Remote)
    );
    assert_eq!(
        target(&Settings::new("/tmp", "bitmagnet", "reader")),
        Err(Refusal::BadSettings)
    );
}

#[test]
fn settings_are_structured() {
    let ok = Settings::new("db.example", "bitmagnet", "reader");
    for bad in [
        Settings::new("db.example host=evil", "bitmagnet", "reader"),
        Settings::new("a,b", "bitmagnet", "reader"),
        Settings::new("", "bitmagnet", "reader"),
        Settings::new("db.example", "", "reader"),
        Settings::new("db.example", "bitmagnet", &"u".repeat(64)),
        Settings::new("db.example", "bit\0magnet", "reader"),
        Settings {
            port: 0,
            ..ok.clone()
        },
        Settings {
            statement_timeout: Duration::ZERO,
            ..ok.clone()
        },
    ] {
        assert_eq!(target(&bad), Err(Refusal::BadSettings), "{bad:?}");
    }
}

#[test]
fn every_session_is_read_only_and_bounded() {
    let sql = session_sql(Duration::from_secs(30));
    for part in [
        "default_transaction_read_only = on",
        "statement_timeout = 30000",
        "lock_timeout = 10000",
        "idle_in_transaction_session_timeout = 90000",
        "search_path = pg_catalog",
        "row_security = off",
        "constraint_exclusion = off",
    ] {
        assert!(sql.contains(part), "{part}");
    }
    // Every read of a read table reads it alone, never a child.
    let only = |sql: &str| {
        sql.contains("public.torrent")
            && sql.matches("public.torrent").count() == sql.matches("ONLY public.torrent").count()
    };
    assert!(only(ENDS_SQL), "{ENDS_SQL}");
    // Every read is schema-qualified: nothing resolves through a search
    // path the source controls.
    for caps in [
        Caps {
            files_status: true,
            files_count: true,
            pieces: Pieces::Table,
        },
        Caps {
            files_status: false,
            files_count: false,
            pieces: Pieces::Columns,
        },
    ] {
        for sql in [torrents_sql(&caps, true), files_sql(false)] {
            assert!(only(&sql), "{sql}");
            for table in ["torrents ", "torrent_files ", "torrent_pieces "] {
                for kw in ["FROM", "JOIN"] {
                    assert!(
                        !sql.contains(&format!("{kw} {table}")),
                        "unqualified: {sql}"
                    );
                }
            }
        }
    }
}

#[test]
fn refusals_map_to_job_reasons() {
    assert_eq!(
        Refusal::SourceChanged.job_reason(),
        Some(Reason::SourceChanged)
    );
    assert_eq!(
        Refusal::Unavailable("auth_failed").job_reason(),
        Some(Reason::NeedsCredentials)
    );
    assert_eq!(
        Refusal::NotQuiescent.job_reason(),
        Some(Reason::SourceUnavailable)
    );
    for r in [
        Refusal::TlsRequired,
        Refusal::BadSettings,
        Refusal::UnsupportedSchema(vec![]),
        Refusal::BadKey,
        Refusal::Cancelled,
    ] {
        assert_eq!(r.job_reason(), None, "{r:?}");
    }
}

/// A fake PostgreSQL server on 127.0.0.1 that answers the SSLRequest,
/// completes a TLS handshake with `testdata/server.pem` (for `localhost`,
/// issued by `testdata/ca.pem`), and then refuses the password. Reaching
/// that refusal proves the handshake verified.
async fn fake_tls_server() -> u16 {
    fake_tls_server_with(auth_refusal()).await
}

/// The server's password refusal: an ErrorResponse with SQLSTATE 28P01.
fn auth_refusal() -> Vec<u8> {
    let fields = b"SFATAL\0VFATAL\0C28P01\0Mno\0\0";
    let mut msg = vec![b'E'];
    msg.extend_from_slice(&(fields.len() as u32 + 4).to_be_bytes());
    msg.extend_from_slice(fields);
    msg
}

/// [`fake_tls_server`], answering the startup message with `reply`.
async fn fake_tls_server_with(reply: Vec<u8>) -> u16 {
    fake_tls_server_as(
        reply,
        include_bytes!("testdata/server.pem"),
        include_bytes!("testdata/server.key"),
    )
    .await
}

/// [`fake_tls_server_with`], presenting this certificate and key.
async fn fake_tls_server_as(reply: Vec<u8>, cert: &[u8], key: &[u8]) -> u16 {
    use rustls::pki_types::PrivateKeyDer;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let chain: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(cert)
        .collect::<Result<_, _>>()
        .unwrap();
    let key = PrivateKeyDer::from_pem_slice(key).unwrap();
    let config = rustls::ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::ring::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .unwrap()
    .with_no_client_auth()
    .with_single_cert(chain, key)
    .unwrap();
    let acceptor = tokio_rustls::TlsAcceptor::from(Arc::new(config));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let acceptor = acceptor.clone();
            let msg = reply.clone();
            tokio::spawn(async move {
                let mut ssl_request = [0u8; 8];
                tcp.read_exact(&mut ssl_request).await?;
                tcp.write_all(b"S").await?;
                let mut tls = acceptor.accept(tcp).await?;
                let len = tls.read_u32().await? as usize;
                let mut startup = vec![0; len.saturating_sub(4).min(4096)];
                tls.read_exact(&mut startup).await?;
                tls.write_all(&msg).await?;
                tls.shutdown().await
            });
        }
    });
    port
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn certificates_and_names_are_verified() {
    let port = fake_tls_server().await;
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bitmagnet/testdata");
    let connect = |host: &str, ca: Option<&str>| {
        let mut s = Settings::new(host, "bitmagnet", "reader");
        s.port = port;
        s.tls = Tls::Verify {
            ca_file: ca.map(|c| testdata.join(c)),
        };
        async move { super::conn::connect(&s).await.map(|_| ()) }
    };
    // Not in the platform's trust store.
    assert_eq!(
        connect("localhost", None).await,
        Err(Refusal::Unavailable("tls_failed"))
    );
    // Issued by a CA we weren't told to trust.
    assert_eq!(
        connect("localhost", Some("other-ca.pem")).await,
        Err(Refusal::Unavailable("tls_failed"))
    );
    // The right CA, but the certificate is for `localhost`, not this name.
    assert_eq!(
        connect("127.0.0.1", Some("ca.pem")).await,
        Err(Refusal::Unavailable("tls_failed"))
    );
    // The right CA and name: the handshake passes and the server's own
    // password refusal comes back.
    assert_eq!(
        connect("localhost", Some("ca.pem")).await,
        Err(Refusal::Unavailable("auth_failed"))
    );
    // A CA file that isn't one.
    assert_eq!(
        connect("localhost", Some("server.key")).await,
        Err(Refusal::Unavailable("ca_file_invalid"))
    );
}

fn arb_bytes() -> impl Strategy<Value = Bytes> {
    prop_oneof![
        Just(Bytes::Null),
        any::<u64>().prop_map(Bytes::TooLong),
        prop::collection::vec(any::<u8>(), 0..40).prop_map(Bytes::Value),
        prop::collection::vec(prop_oneof![Just(b'/'), Just(b'a'), Just(0xff)], 0..12)
            .prop_map(Bytes::Value),
    ]
}

fn arb_status() -> impl Strategy<Value = Status> {
    prop_oneof![
        Just(Status::Single),
        Just(Status::Multi),
        Just(Status::OverThreshold),
        Just(Status::NoInfo),
    ]
}

fn arb_torrent() -> impl Strategy<Value = RawTorrent> {
    (
        prop_oneof![
            prop::collection::vec(any::<u8>(), 0..33),
            prop::collection::vec(any::<u8>(), 20..21)
        ],
        arb_bytes(),
        prop::option::of(prop_oneof![any::<i64>(), -2i64..10_000]),
        prop::option::of(any::<bool>()),
        arb_status(),
        prop::option::of(-1i32..5),
        (
            prop::option::of(prop_oneof![any::<i64>(), 1i64..5]),
            prop::option::of(prop_oneof![any::<i32>(), 0i32..100]),
        ),
        prop::option::of(any::<i64>()),
    )
        .prop_map(
            |(
                key,
                name,
                size,
                private,
                status,
                files_count,
                (piece_length, pieces_len),
                created_at,
            )| {
                RawTorrent {
                    key,
                    name,
                    size,
                    private,
                    status,
                    files_count,
                    piece_length,
                    pieces_len,
                    created_at,
                }
            },
        )
}

fn arb_file() -> impl Strategy<Value = RawFile> {
    (
        prop::option::of(-1i32..6),
        arb_bytes(),
        prop::option::of(prop_oneof![any::<i64>(), -1i64..3_000]),
    )
        .prop_map(|(index, path, size)| RawFile { index, path, size })
}

proptest! {
    /// Arbitrary bytes, odd sizes and missing values: the mapping never
    /// panics, and what it claims holds.
    #[test]
    fn the_mapping_keeps_its_claims(
        row in arb_torrent(),
        files in prop::collection::vec(arb_file(), 0..8),
        overflow in 0u32..3,
    ) {
        let mut findings = Findings::default();
        let r = Normaliser { now: NOW }.torrent(&row, &files, overflow, &mut findings);
        let good_hash = row.key.len() == 20 && row.key.iter().any(|b| *b != 0);
        match r {
            Record::Invalid(f) => {
                prop_assert!(!good_hash);
                prop_assert_eq!(f, Finding::BadHash);
            }
            Record::Candidate(c) => {
                prop_assert!(good_hash);
                prop_assert!(c.name.is_none() || c.size.is_none());
                prop_assert!(c.name.as_ref().is_none_or(|n| !n.is_empty() && n.len() <= 4096));
                prop_assert!(c.size.is_none_or(|s| s > 0));
                prop_assert_eq!(c.private, row.private == Some(true));
            }
            Record::Torrent(t) => {
                prop_assert!(good_hash);
                prop_assert!(!t.name.is_empty() && t.name.len() <= 4096 && t.size > 0);
                prop_assert_eq!(t.private, row.private == Some(true));
                prop_assert!(t.source_at.is_none_or(|d| d >= MIN_DATE));
                if t.single_file {
                    prop_assert!(files.is_empty() && overflow == 0);
                    prop_assert_eq!(t.files.len(), 1);
                } else {
                    prop_assert_eq!(t.files.len() as u64 + u64::from(t.files_dropped),
                        files.len() as u64 + u64::from(overflow));
                }
                let complete = t.completeness == Completeness::ReportedComplete;
                prop_assert_eq!(complete, t.repair == 0);
                if complete {
                    prop_assert_eq!(t.files_dropped, 0);
                    prop_assert_eq!(t.files.iter().map(|f| f.size).sum::<u64>(), t.size);
                    prop_assert!(t.single_file || row.status == Status::Multi);
                }
                if t.piece_count > 0 {
                    prop_assert_eq!(t.size.div_ceil(t.piece_len), t.piece_count);
                }
                for f in &t.files {
                    prop_assert!(!f.path.is_empty() && f.path.iter().all(|s| !s.is_empty()));
                }
            }
        }
    }
}

#[test]
fn only_the_restore_guides_postgresql_is_read() {
    assert_eq!(version_refusal(160_015), None);
    assert_eq!(version_refusal(150_004), None);
    assert_eq!(version_refusal(140_010), None);
    for older in [130_012, 120_000, 90_624] {
        assert_eq!(
            version_refusal(older).map(|r| r.label()),
            Some("unsupported_schema"),
            "{older}"
        );
    }
    for newer in [170_000, 170_005, 180_001] {
        assert_eq!(
            version_refusal(newer).map(|r| r.label()),
            Some("unsupported_schema"),
            "{newer}"
        );
    }
}

#[test]
fn named_objects_are_safe_text_and_bounded() {
    let raw: Vec<Vec<u8>> = (0..12)
        .map(|i| format!("index own_{i} \u{1b}[2J\n").into_bytes())
        .collect();
    let kept = super::named(&raw);
    assert_eq!(kept.len(), MAX_OBJECTS + 1);
    assert_eq!(kept.last().map(String::as_str), Some("and more"));
    assert!(
        kept.iter()
            .all(|n| n.bytes().all(|b| b.is_ascii_graphic() || b == b' '))
    );
    assert!(kept[0].starts_with("index own_0 ?"));
    let long = super::named(&[vec![b'a'; 1000]]);
    assert_eq!(long[0].len(), MAX_NAMED);
}

/// A fake PostgreSQL server on 127.0.0.1 with no TLS that answers the
/// startup message with `reply`, then holds the connection open.
async fn fake_plain_server(reply: Vec<u8>) -> u16 {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                return;
            };
            let msg = reply.clone();
            tokio::spawn(async move {
                let len = tcp.read_u32().await? as usize;
                let mut startup = vec![0; len.saturating_sub(4).min(4096)];
                tcp.read_exact(&mut startup).await?;
                tcp.write_all(&msg).await?;
                // Held open until the client goes.
                let mut rest = Vec::new();
                tcp.read_to_end(&mut rest).await.map(|_| ())
            });
        }
    });
    port
}

/// A server on 127.0.0.1 with no TLS that answers the startup message
/// with the first of `replies`, and each message after it with the next.
/// The receiver gets every byte the client sent after its startup
/// message, once the client is gone.
async fn stand_in(replies: Vec<Vec<u8>>) -> (u16, tokio::sync::oneshot::Receiver<Vec<u8>>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let (tx, rx) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let (tcp, _) = listener.accept().await.unwrap();
        tx.send(answer(tcp, replies).await).ok();
    });
    (port, rx)
}

async fn answer<S>(mut s: S, replies: Vec<Vec<u8>>) -> Vec<u8>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let len = s.read_u32().await.unwrap() as usize;
    s.read_exact(&mut vec![0; len - 4]).await.unwrap();
    let mut sent = Vec::new();
    for reply in replies {
        s.write_all(&reply).await.ok();
        let mut head = [0; 5];
        if s.read_exact(&mut head).await.is_err() {
            return sent;
        }
        sent.extend_from_slice(&head);
        let len = u32::from_be_bytes(head[1..].try_into().unwrap()) as usize;
        let mut body = vec![0; len - 4];
        s.read_exact(&mut body).await.unwrap();
        sent.extend(body);
    }
    s.read_to_end(&mut sent).await.ok();
    sent
}

/// An authentication message of this kind.
fn auth(kind: u32, data: &[u8]) -> Vec<u8> {
    let mut msg = header(b'R', 8 + data.len() as u32);
    msg.extend_from_slice(&kind.to_be_bytes());
    msg.extend_from_slice(data);
    msg
}

const OFFER: &[u8] = b"SCRAM-SHA-256\0\0";
const PW: &[u8] = b"correct horse";

fn plain_settings(port: u16, password: Option<&[u8]>) -> Settings {
    let mut s = Settings::new("127.0.0.1", "bitmagnet", "reader");
    s.port = port;
    s.tls = Tls::PlaintextLoopback;
    s.password = password.map(|p| Password::new(p.to_vec()));
    s
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_tls_only_scram_is_answered() {
    use SignInRefusal::*;
    for (first, want) in [
        (auth(3, b""), ClearText),
        (auth(5, b"salt"), Md5),
        // Kerberos, SCM, GSS and SSPI, and a kind there is none of.
        (auth(2, b""), Other),
        (auth(6, b""), Other),
        (auth(7, b""), Other),
        (auth(9, b""), Other),
        (auth(99, b""), Other),
        // SASL without SCRAM-SHA-256, and SCRAM's later steps first.
        (auth(10, b"SCRAM-SHA-256-PLUS\0\0"), Other),
        (auth(10, b"OAUTHBEARER\0\0"), Other),
        (auth(11, b"r=a,s=YQ==,i=4096"), Other),
        (auth(12, b"v=YQ=="), Other),
        // Too short to say what it asks, and too long to be one.
        (header(b'R', 4), Other),
        (auth(10, &[b'a'; 5_000]), Other),
        // A password is set, and isn't asked for.
        (auth(0, b""), NotAsked),
    ] {
        let (port, sent) = stand_in(vec![first.clone()]).await;
        let got = conn::connect(&plain_settings(port, Some(PW))).await;
        assert_eq!(got.map(|_| ()), Err(Refusal::SignIn(want)), "{first:?}");
        assert_eq!(sent.await.unwrap(), b"", "{first:?}");
    }
}

/// Connects to a server that offers SCRAM and answers the client's first
/// message with `first`, then with `then`.
async fn scram(
    first: impl Fn(&str) -> Vec<u8> + Send + 'static,
    then: Vec<u8>,
) -> (Result<(), Refusal>, usize) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let server = tokio::spawn(async move {
        let (mut s, _) = listener.accept().await.unwrap();
        let len = s.read_u32().await.unwrap() as usize;
        s.read_exact(&mut vec![0; len - 4]).await.unwrap();
        s.write_all(&auth(10, OFFER)).await.unwrap();
        assert_eq!(s.read_u8().await.unwrap(), b'p');
        let len = s.read_u32().await.unwrap() as usize;
        let mut hello = vec![0; len - 4];
        s.read_exact(&mut hello).await.unwrap();
        // The first message names no user and holds a random nonce only.
        let hello = String::from_utf8(hello).unwrap();
        let (_, nonce) = hello.split_once("n,,n=,r=").unwrap();
        s.write_all(&first(nonce)).await.unwrap();
        // The proof, if the client goes on.
        let mut proof = Vec::new();
        if let Ok(tag) = s.read_u8().await {
            let len = s.read_u32().await.unwrap() as usize;
            proof.resize(len - 4, 0);
            s.read_exact(&mut proof).await.unwrap();
            assert_eq!(tag, b'p');
            s.write_all(&then).await.ok();
            // Nothing more until the client goes.
            let mut rest = Vec::new();
            s.read_to_end(&mut rest).await.ok();
            assert!(rest.is_empty(), "{rest:?}");
        }
        proof.len()
    });
    let got = conn::connect(&plain_settings(port, Some(PW))).await;
    (got.map(|_| ()), server.await.unwrap())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_scram_exchange_is_bounded_and_the_server_proves_itself() {
    use SignInRefusal::*;
    let rounds = |i: &'static str| {
        move |nonce: &str| auth(11, format!("r={nonce}x,s=c2FsdA==,i={i}").as_bytes())
    };
    let fail = |r| Err(Refusal::SignIn(r));
    // Out of range, before a proof is computed.
    for i in ["0", "1", "4095", "100001", "4294967295", "99999999999999"] {
        let (got, proof) = scram(rounds(i), Vec::new()).await;
        assert_eq!((got, proof), (fail(Rounds), 0), "{i}");
    }
    // The most that's let through is what the client computes too.
    let (_, proof) = scram(rounds("100000"), auth(0, b"")).await;
    assert!(proof > 0);
    // Not a count, or more than SCRAM's three fields.
    for i in ["", "-1", "+4096", "4096 ", "4096,m=x"] {
        let (got, proof) = scram(rounds(i), Vec::new()).await;
        assert_eq!((got, proof), (fail(Other), 0), "{i}");
    }
    // A nonce that isn't built on the client's.
    let (got, proof) = scram(|_| auth(11, b"r=another,s=c2FsdA==,i=4096"), Vec::new()).await;
    assert_eq!((got, proof), (fail(Unproved), 0));
    // The exchange runs, and the server's answer doesn't prove anything.
    for (then, want) in [
        (
            auth(12, b"v=AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA="),
            Unproved,
        ),
        (auth(0, b""), Other),
        (auth(3, b""), ClearText),
        (auth(5, b"salt"), Md5),
        (auth(10, OFFER), Other),
    ] {
        let (got, proof) = scram(rounds("4096"), then.clone()).await;
        assert_eq!(got, fail(want), "{then:?}");
        assert!(proof > 0, "{then:?}");
    }
    // The server's own refusal still comes through as one.
    let (got, _) = scram(rounds("4096"), auth_refusal()).await;
    assert_eq!(got, Err(Refusal::Unavailable("auth_failed")));
}

#[test]
fn a_second_sign_in_is_refused_and_split_reads_change_nothing() {
    let run = |password: bool, messages: &[Vec<u8>], size: usize| {
        let meter = conn::Meter::new();
        let read = through_guard_signing_in(messages.concat(), vec![size], &meter, password);
        (
            read.map(|b| b.len()).ok(),
            meter.refusal(Refusal::Cancelled),
        )
    };
    let scram = [
        auth(10, OFFER),
        auth(11, b"r=ab,s=YQ==,i=100000"),
        auth(12, b"v=YQ=="),
        auth(0, b""),
        header(b'Z', 4),
    ];
    let all = scram.concat().len();
    // What an offer may hold beside its kind (4 bytes).
    const MOST: usize = 4_096 - 4;
    for size in [1, 3, 7, 4096] {
        // SCRAM once, and no sign-in at all when there's no password.
        assert_eq!(run(true, &scram, size), (Some(all), Refusal::Cancelled));
        let trust = [auth(0, b""), header(b'Z', 4)];
        assert_eq!(run(false, &trust, size).1, Refusal::Cancelled);
        // Anything asked for after it.
        for (again, want) in [
            (auth(0, b""), SignInRefusal::Other),
            (auth(3, b""), SignInRefusal::ClearText),
            (auth(5, b"salt"), SignInRefusal::Md5),
            (auth(10, OFFER), SignInRefusal::Other),
        ] {
            for start in [&scram[..], &trust[..]] {
                let messages = [start, std::slice::from_ref(&again)].concat();
                let password = start.len() > 2;
                assert_eq!(
                    run(password, &messages, size),
                    (None, Refusal::SignIn(want)),
                    "{again:?} {size}"
                );
            }
        }
        // An offer as long as is read, and one byte more.
        for (more, want) in [
            (0, (Some(all + MOST - OFFER.len()), Refusal::Cancelled)),
            (1, (None, Refusal::SignIn(SignInRefusal::Other))),
        ] {
            let mut offer = OFFER[..OFFER.len() - 1].to_vec();
            offer.resize(MOST + more, b'x');
            let mut long = scram.clone();
            long[0] = auth(10, &offer);
            assert_eq!(run(true, &long, size), want, "{more} {size}");
        }
        // Signed in before the server showed its proof.
        let early = [scram[0].clone(), scram[1].clone(), auth(0, b"")];
        assert_eq!(
            run(true, &early, size),
            (None, Refusal::SignIn(SignInRefusal::Other))
        );
    }
}

proptest! {
    /// Whatever a server sends to sign in with, however it's split: only
    /// SCRAM's exchange is read to its end when a password is set.
    #[test]
    fn no_other_sign_in_gets_through(
        messages in prop::collection::vec(
            prop_oneof![
                Just(auth(0, b"")),
                Just(auth(10, OFFER)),
                Just(auth(12, b"v=YQ==")),
                (0u32..2_000_000).prop_map(|i| auth(11, format!("r=a,s=YQ==,i={i}").as_bytes())),
                (0u32..14, prop::collection::vec(any::<u8>(), 0..40))
                    .prop_map(|(kind, data)| auth(kind, &data)),
            ],
            1..6,
        ),
        sizes in prop::collection::vec(1usize..40, 1..5),
    ) {
        let read = through_guard_signing_in(messages.concat(), sizes, &conn::Meter::new(), true);
        let kinds: Vec<u8> = messages.iter().map(|m| m[8]).collect();
        let order = [10, 11, 12, 0];
        let in_order = kinds.len() <= 4 && kinds == order[..kinds.len()];
        if read.is_ok() {
            prop_assert!(in_order, "{kinds:?}");
        }
    }
}

#[cfg(unix)]
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_unix_socket_follows_the_same_sign_in_rule() {
    let dir = tempfile::tempdir().unwrap();
    let listener = tokio::net::UnixListener::bind(dir.path().join(".s.PGSQL.5432")).unwrap();
    let mut s = plain_settings(5432, Some(PW));
    s.host = dir.path().to_str().unwrap().into();
    for (first, want) in [
        (auth(3, b""), SignInRefusal::ClearText),
        (auth(5, b"salt"), SignInRefusal::Md5),
        (auth(0, b""), SignInRefusal::NotAsked),
    ] {
        let server = async {
            let (socket, _) = listener.accept().await.unwrap();
            answer(socket, vec![first]).await
        };
        let (got, sent) = tokio::join!(async { conn::connect(&s).await.map(|_| ()) }, server);
        assert_eq!(got, Err(Refusal::SignIn(want)));
        assert_eq!(sent, b"");
    }
}

#[test]
fn the_sign_in_messages_name_the_ways_out() {
    for why in [
        SignInRefusal::ClearText,
        SignInRefusal::Md5,
        SignInRefusal::Other,
    ] {
        let text = Refusal::SignIn(why).to_string();
        for part in ["SCRAM", "password_encryption", "again", "connect with TLS"] {
            assert!(text.contains(part), "{part}: {text}");
        }
        // The restore checker has no TLS to offer.
        let short = why.to_string();
        assert!(short.contains("password_encryption"), "{short}");
        assert!(!short.contains("connect with TLS"), "{short}");
        assert!(!short.contains("--allow-plaintext"), "{short}");
    }
    let md5 = Refusal::SignIn(SignInRefusal::Md5);
    assert!(md5.to_string().contains("PostgreSQL 13 and older"));
    assert_eq!(md5.label(), "sign_in_refused");
    // Put right, the same job carries on.
    assert_eq!(md5.job_reason(), Some(Reason::SourceUnavailable));
}

/// A message header: a tag and a length that counts itself.
fn header(tag: u8, len: u32) -> Vec<u8> {
    let mut h = vec![tag];
    h.extend_from_slice(&len.to_be_bytes());
    h
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_message_over_the_frame_limit_is_refused_on_either_transport() {
    let over = || header(b'R', conn::MAX_FRAME as u32);
    let at_limit = || {
        // An ErrorResponse padded to exactly the limit reaches the
        // password refusal.
        let fields = b"SFATAL\0VFATAL\0C28P01\0Mno\0";
        let pad = conn::MAX_FRAME as usize - 1 - 4 - fields.len() - 1;
        let mut body = fields.to_vec();
        body.extend(std::iter::repeat_n(b'x', pad - 1));
        body.extend_from_slice(b"\0\0");
        let mut msg = header(b'E', body.len() as u32 + 4);
        msg.extend_from_slice(&body);
        assert_eq!(msg.len() as u64, conn::MAX_FRAME);
        msg
    };
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bitmagnet/testdata");
    let tls = |port: u16| {
        let mut s = Settings::new("localhost", "bitmagnet", "reader");
        s.port = port;
        s.tls = Tls::Verify {
            ca_file: Some(testdata.join("ca.pem")),
        };
        s
    };
    let plain = |port: u16| {
        let mut s = Settings::new("127.0.0.1", "bitmagnet", "reader");
        s.port = port;
        s.tls = Tls::PlaintextLoopback;
        s
    };
    let connect = |s: Settings| async move { conn::connect(&s).await.map(|_| ()) };
    for (reply, want) in [
        (over(), Refusal::UnexpectedReply),
        (header(b'R', 3), Refusal::UnexpectedReply),
        (at_limit(), Refusal::Unavailable("auth_failed")),
        (auth_refusal(), Refusal::Unavailable("auth_failed")),
    ] {
        let port = fake_tls_server_with(reply.clone()).await;
        assert_eq!(connect(tls(port)).await, Err(want.clone()), "TLS");
        let port = fake_plain_server(reply).await;
        assert_eq!(connect(plain(port)).await, Err(want), "plaintext");
    }
}

/// Yields its bytes in chunks of the given sizes, cycling.
struct Chunked {
    data: Vec<u8>,
    at: usize,
    sizes: Vec<usize>,
    turn: usize,
}

impl tokio::io::AsyncRead for Chunked {
    fn poll_read(
        mut self: std::pin::Pin<&mut Self>,
        _: &mut std::task::Context<'_>,
        buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        let size = self.sizes[self.turn % self.sizes.len()].max(1);
        self.turn += 1;
        let n = size.min(buf.remaining()).min(self.data.len() - self.at);
        let at = self.at;
        buf.put_slice(&self.data[at..at + n]);
        self.at += n;
        std::task::Poll::Ready(Ok(()))
    }
}

/// Reads everything through a guard; the bytes, or the error.
fn through_guard(
    data: Vec<u8>,
    sizes: Vec<usize>,
    meter: &conn::Meter,
) -> std::io::Result<Vec<u8>> {
    read_guard(data, sizes, meter, None)
}

/// [`through_guard`] of a connection without TLS.
fn through_guard_signing_in(
    data: Vec<u8>,
    sizes: Vec<usize>,
    meter: &conn::Meter,
    password: bool,
) -> std::io::Result<Vec<u8>> {
    read_guard(data, sizes, meter, Some(signin::SignIn::new(password)))
}

fn read_guard(
    data: Vec<u8>,
    sizes: Vec<usize>,
    meter: &conn::Meter,
    sign_in: Option<signin::SignIn>,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::AsyncReadExt;
    let mut g = conn::Guard::new(
        Chunked {
            data,
            at: 0,
            sizes,
            turn: 0,
        },
        meter.clone(),
    );
    g.sign_in = sign_in;
    let mut out = Vec::new();
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(g.read_to_end(&mut out))
        .map(|_| out)
}

fn frames(bodies: &[usize]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, n) in bodies.iter().enumerate() {
        out.extend(header(b'D', *n as u32 + 4));
        out.extend(std::iter::repeat_n(i as u8, *n));
    }
    out
}

proptest! {
    #[test]
    fn the_guard_passes_well_formed_messages_however_they_are_split(
        bodies in prop::collection::vec(prop_oneof![0usize..64, 60_000usize..70_000], 0..20),
        sizes in prop::collection::vec(1usize..9_000, 1..8),
    ) {
        let data = frames(&bodies);
        let meter = conn::Meter::new();
        let out = through_guard(data.clone(), sizes, &meter).unwrap();
        prop_assert_eq!(&out, &data);
        prop_assert_eq!(meter.received(), data.len() as u64);
        prop_assert!(!meter.tripped());
    }

    #[test]
    fn the_guard_stops_at_the_first_bad_length(
        bodies in prop::collection::vec(0usize..200, 0..10),
        bad in prop_oneof![0u32..4, (conn::MAX_FRAME as u32)..=u32::MAX],
        sizes in prop::collection::vec(1usize..300, 1..8),
    ) {
        let mut data = frames(&bodies);
        data.extend(header(b'D', bad));
        data.extend([0; 64]);
        let meter = conn::Meter::new();
        prop_assert!(through_guard(data, sizes, &meter).is_err());
        prop_assert!(meter.tripped());
    }

    #[test]
    fn the_guard_stops_past_its_budget(
        bodies in prop::collection::vec(0usize..2_000, 1..20),
        allow in 0u64..20_000,
    ) {
        let data = frames(&bodies);
        let meter = conn::Meter::new();
        meter.allow(allow);
        let r = through_guard(data.clone(), vec![512], &meter);
        prop_assert_eq!(r.is_err(), data.len() as u64 > allow);
        prop_assert_eq!(meter.tripped(), data.len() as u64 > allow);
    }
}

#[test]
fn a_tripped_guard_stays_stopped() {
    let meter = conn::Meter::new();
    assert!(through_guard(header(b'D', 2), vec![5], &meter).is_err());
    assert!(through_guard(frames(&[1]), vec![5], &meter).is_err());
}

fn file_key() -> impl Strategy<Value = (Vec<u8>, Option<i32>)> {
    (
        prop::collection::vec(0u8..4, 0..3),
        prop::option::of(-2i32..3),
    )
}

/// `ORDER BY info_hash, index` with NULL last.
fn sort_key(k: &(Vec<u8>, Option<i32>)) -> (Vec<u8>, (u8, i32)) {
    (k.0.clone(), k.1.map_or((1, 0), |i| (0, i)))
}

proptest! {
    #[test]
    fn file_rows_in_order_inside_the_range_are_admitted(
        mut rows in prop::collection::vec(file_key(), 0..12),
        inclusive in any::<bool>(),
    ) {
        rows.sort_by_key(sort_key);
        let (lower, upper) = (vec![], vec![9; 3]);
        let mut order = FileOrder::new(&lower, true, &upper);
        for (k, i) in &rows {
            prop_assert!(order.admit(k, *i));
        }
        // An exclusive lower bound admits only keys above it.
        let lower = vec![1];
        let mut order = FileOrder::new(&lower, inclusive, &upper);
        let inside: Vec<_> = rows
            .iter()
            .filter(|(k, _)| if inclusive { *k >= lower } else { *k > lower })
            .collect();
        for (k, i) in inside {
            prop_assert!(order.admit(k, *i));
        }
    }

    #[test]
    fn a_file_row_that_goes_back_or_leaves_the_range_is_refused(
        rows in prop::collection::vec(file_key(), 0..12),
    ) {
        let (lower, upper) = (vec![1], vec![2, 2]);
        let mut order = FileOrder::new(&lower, false, &upper);
        let mut last: Option<(Vec<u8>, (u8, i32))> = None;
        for row in &rows {
            let key = sort_key(row);
            let want = row.0 > lower
                && row.0 <= upper
                && last.as_ref().is_none_or(|l| key >= *l);
            prop_assert_eq!(order.admit(&row.0, row.1), want, "{:?}", row);
            if !want {
                break;
            }
            last = Some(key);
        }
    }
}

#[test]
fn a_file_key_over_the_keyset_limit_is_refused() {
    let upper = vec![0xff; MAX_KEY + 2];
    let mut order = FileOrder::new(&[], true, &upper);
    assert!(order.admit(&[0xff; MAX_KEY], Some(0)));
    assert!(!order.admit(&[0xff; MAX_KEY + 1], Some(0)));
}

#[test]
fn a_guarded_value_over_its_limit_is_refused() {
    assert_eq!(
        Bytes::guarded(Some(vec![b'a'; 10]), Some(10), 10),
        Ok(Bytes::Value(vec![b'a'; 10]))
    );
    assert_eq!(
        Bytes::guarded(Some(vec![b'a'; 11]), Some(11), 10),
        Err(Refusal::UnexpectedReply)
    );
    assert_eq!(Bytes::guarded(None, Some(11), 10), Ok(Bytes::TooLong(11)));
    assert_eq!(Bytes::guarded(None, None, 10), Ok(Bytes::Null));
}

proptest! {
    #[test]
    fn a_torrent_key_follows_only_a_lower_one(
        key in prop::collection::vec(any::<u8>(), 0..24),
        floor in prop::option::of(prop::collection::vec(any::<u8>(), 0..24)),
    ) {
        let want = floor.as_ref().is_none_or(|f| key > *f);
        prop_assert_eq!(follows(&key, floor.as_deref()), want);
        // A repeat never follows.
        prop_assert!(!follows(&key, Some(&key)));
    }
}

#[test]
fn a_torrent_key_over_the_keyset_limit_never_follows() {
    assert!(follows(&[1; MAX_KEY], None));
    assert!(!follows(&[1; MAX_KEY + 1], None));
    assert!(!follows(&[1; MAX_KEY + 1], Some(&[0])));
}

#[test]
fn a_budget_counts_from_the_point_it_is_set() {
    // Raised: the new budget counts from here, whatever came first.
    let meter = conn::Meter::new();
    meter.allow(10);
    assert!(through_guard(frames(&[5]), vec![64], &meter).is_ok());
    meter.allow(1_000);
    assert!(through_guard(frames(&[500]), vec![64], &meter).is_ok());
    // Lowered: what's left is the new budget, not the old one.
    let meter = conn::Meter::new();
    meter.allow(1_000);
    assert!(through_guard(frames(&[50]), vec![64], &meter).is_ok());
    meter.allow(20);
    assert!(through_guard(frames(&[50]), vec![64], &meter).is_err());
    assert!(meter.tripped());
}

#[test]
fn a_new_meter_allows_the_check_budget() {
    // Messages each under the frame limit: four fit, five don't.
    let meter = conn::Meter::new();
    let fits = frames(&[1_000_000; 4]);
    assert!(fits.len() as u64 <= MAX_CHECK_BYTES);
    assert!(through_guard(fits, vec![65_536], &meter).is_ok());
    let meter = conn::Meter::new();
    let over = frames(&[1_000_000; 5]);
    assert!(over.len() as u64 > MAX_CHECK_BYTES);
    assert!(through_guard(over, vec![65_536], &meter).is_err());
}

/// A route that records where it was asked to go and connects to a
/// loopback port in its place.
struct Recorder {
    port: u16,
    asked: std::sync::Mutex<Vec<(String, u16)>>,
}

impl Dial for Recorder {
    fn dial<'a>(&'a self, host: &'a str, port: u16) -> DialFuture<'a> {
        self.asked.lock().unwrap().push((host.to_owned(), port));
        Box::pin(async move {
            let s = tokio::net::TcpStream::connect(("127.0.0.1", self.port))
                .await
                .map_err(|_| Refusal::Unavailable("connect_failed"))?;
            Ok(Box::new(s) as Box<dyn Routed>)
        })
    }
}

fn tls_settings(host: &str, ca: &str) -> Settings {
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bitmagnet/testdata");
    let mut s = Settings::new(host, "bitmagnet", "reader");
    s.port = 6543;
    s.tls = Tls::Verify {
        ca_file: Some(testdata.join(ca)),
    };
    s
}

/// A resolver for a local name, answering `ips`.
fn answers(ips: &[&str]) -> impl FnOnce(&str, u16) -> std::io::Result<Vec<std::net::IpAddr>> {
    let ips: Vec<std::net::IpAddr> = ips.iter().map(|i| i.parse().unwrap()).collect();
    move |_, _| Ok(ips)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_host_needs_a_route() {
    for host in ["db.example", "93.184.216.34", "[2606:4700::1111]"] {
        let s = tls_settings(host, "route-ca.pem");
        assert_eq!(target(&s), Ok(Target::Remote), "{host}");
        assert_eq!(
            conn::connect(&s).await.map(|_| ()),
            Err(Refusal::RouteUnavailable("no_route")),
            "{host}"
        );
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn remote_host_connects_through_the_route() {
    let port = fake_tls_server_as(
        auth_refusal(),
        include_bytes!("testdata/route-server.pem"),
        include_bytes!("testdata/route-server.key"),
    )
    .await;
    let recorder = Arc::new(Recorder {
        port,
        asked: std::sync::Mutex::new(Vec::new()),
    });
    let connect = |host: &str, ca: &str| {
        let mut s = tls_settings(host, ca);
        s.route = Some(Route(recorder.clone()));
        async move { conn::connect(&s).await.map(|_| ()) }
    };
    // The handshake runs over the route's stream, verified against the
    // name as given: the server's own password refusal comes back.
    assert_eq!(
        connect("db.example", "route-ca.pem").await,
        Err(Refusal::Unavailable("auth_failed"))
    );
    // A CA that didn't issue the certificate.
    assert_eq!(
        connect("db.example", "ca.pem").await,
        Err(Refusal::Unavailable("tls_failed"))
    );
    // A name the certificate isn't for.
    assert_eq!(
        connect("93.184.216.34", "route-ca.pem").await,
        Err(Refusal::Unavailable("tls_failed"))
    );
    assert_eq!(
        *recorder.asked.lock().unwrap(),
        [
            ("db.example".to_owned(), 6543),
            ("db.example".to_owned(), 6543),
            ("93.184.216.34".to_owned(), 6543),
        ]
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn loopback_and_socket_take_no_route() {
    let port = fake_tls_server().await;
    let recorder = Arc::new(Recorder {
        port,
        asked: std::sync::Mutex::new(Vec::new()),
    });
    let testdata = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/bitmagnet/testdata");
    let mut s = Settings::new("localhost", "bitmagnet", "reader");
    s.port = port;
    s.tls = Tls::Verify {
        ca_file: Some(testdata.join("ca.pem")),
    };
    s.route = Some(Route(recorder.clone()));
    assert_eq!(
        conn::connect(&s).await.map(|_| ()),
        Err(Refusal::Unavailable("auth_failed"))
    );
    let plain = fake_plain_server(auth_refusal()).await;
    let mut s = Settings::new("127.0.0.1", "bitmagnet", "reader");
    s.port = plain;
    s.tls = Tls::PlaintextLoopback;
    s.route = Some(Route(recorder.clone()));
    assert_eq!(
        conn::connect(&s).await.map(|_| ()),
        Err(Refusal::Unavailable("auth_failed"))
    );
    let mut s = Settings::new("/var/run/postgresql", "bitmagnet", "reader");
    s.tls = Tls::PlaintextLoopback;
    assert!(matches!(target(&s), Ok(Target::Socket(_))));
    assert!(recorder.asked.lock().unwrap().is_empty());
}

#[test]
fn local_name_with_a_public_address_takes_the_route() {
    for name in ["pg", "pg.local", "db.lan", "db.home.arpa", "db.internal"] {
        let s = tls_settings(name, "route-ca.pem");
        assert_eq!(
            target_with(&s, answers(&["192.168.1.5", "93.184.216.34"])),
            Ok(Target::Remote),
            "{name}"
        );
        assert_eq!(
            target_with(&s, answers(&["192.168.1.5", "fd00::5"])),
            Ok(Target::Local(vec![
                "192.168.1.5".parse().unwrap(),
                "fd00::5".parse().unwrap()
            ])),
            "{name}"
        );
        assert_eq!(
            target_with(&s, answers(&["127.0.0.1", "::1"])),
            Ok(Target::Loopback(vec![
                "127.0.0.1".parse().unwrap(),
                "::1".parse().unwrap()
            ])),
            "{name}"
        );
    }
    // Any other name is never looked up here.
    let s = tls_settings("db.example", "route-ca.pem");
    assert_eq!(
        target_with(&s, |_, _| panic!("resolved a name the route resolves")),
        Ok(Target::Remote)
    );
}

#[test]
fn metadata_address_is_refused() {
    for host in [
        "169.254.169.254",
        "[fd00:ec2::254]",
        "100.100.100.200",
        "[::ffff:169.254.169.254]",
        "metadata.google.internal",
        "0.0.0.0",
        "224.0.0.1",
    ] {
        let s = tls_settings(host, "route-ca.pem");
        assert_eq!(target(&s), Err(Refusal::AddressRefused), "{host}");
    }
    for answer in [&["169.254.169.254"][..], &["10.0.0.5", "fd00:ec2::254"]] {
        let s = tls_settings("pg.local", "route-ca.pem");
        assert_eq!(
            target_with(&s, answers(answer)),
            Err(Refusal::AddressRefused),
            "{answer:?}"
        );
    }
}

proptest! {
    #[test]
    fn local_hosts_classify_as_local(
        ip in prop_oneof![
            any::<u32>().prop_map(|n| std::net::Ipv4Addr::from((10 << 24) | (n & 0x00ff_ffff)).to_string()),
            any::<u16>().prop_map(|n| format!("192.168.{}.{}", n >> 8, n & 0xff)),
            (16u8..32, any::<u16>()).prop_map(|(b, n)| format!("172.{b}.{}.{}", n >> 8, n & 0xff)),
            (64u8..128, any::<u16>()).prop_map(|(b, n)| format!("100.{b}.{}.{}", n >> 8, n & 0xff)),
            (any::<u16>(), any::<u16>()).prop_map(|(a, b)| format!("[fd{:02x}:{a:x}::{b:x}]", a & 0xff)),
            any::<u16>().prop_map(|n| format!("[fe80::{n:x}]")),
            (1u8..255, 1u8..255).prop_filter("metadata", |(a, b)| (*a, *b) != (169, 254))
                .prop_map(|(a, b)| format!("169.254.{a}.{b}")),
        ],
    ) {
        let s = tls_settings(&ip, "route-ca.pem");
        let want: std::net::IpAddr = ip.trim_matches(['[', ']']).parse().unwrap();
        prop_assert_eq!(target(&s), Ok(Target::Local(vec![want])));
    }

    #[test]
    fn embedding_addresses_are_never_local(
        v4 in any::<u32>(),
        prefix in prop_oneof![Just(0x2002u16), Just(0x64), Just(0)],
    ) {
        let [a, b, c, d] = v4.to_be_bytes();
        let host = match prefix {
            0x2002 => format!("[2002:{:x}:{:x}::1]", u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])),
            0x64 => format!("[64:ff9b::{a}.{b}.{c}.{d}]"),
            _ => format!("[::{a}.{b}.{c}.{d}]"),
        };
        let s = tls_settings(&host, "route-ca.pem");
        let t = target(&s);
        prop_assert!(
            matches!(t, Ok(Target::Remote) | Err(Refusal::AddressRefused)) || (prefix == 0 && v4 <= 1),
            "{host}: {t:?}"
        );
    }
}

#[test]
fn addresses_that_embed_another_are_judged_as_connected() {
    let ip = |t: &str| -> std::net::IpAddr { t.parse().unwrap() };
    for host in [
        "[2002:a00:1::1]",
        "[64:ff9b::a00:1]",
        "[64:ff9b:1::a00:1]",
        "[::a00:1]",
        "[fec0::1]",
    ] {
        let s = tls_settings(host, "route-ca.pem");
        assert_eq!(target(&s), Ok(Target::Remote), "{host}");
    }
    let s = tls_settings("[::ffff:10.0.0.1]", "route-ca.pem");
    assert_eq!(target(&s), Ok(Target::Local(vec![ip("10.0.0.1")])));
    let s = tls_settings("[::ffff:127.0.0.1]", "route-ca.pem");
    assert_eq!(target(&s), Ok(Target::Loopback(vec![ip("127.0.0.1")])));
    for host in ["[2002:a9fe:a9fe::1]", "[64:ff9b::a9fe:a9fe]"] {
        let s = tls_settings(host, "route-ca.pem");
        assert_eq!(target(&s), Err(Refusal::AddressRefused), "{host}");
    }
    let s = tls_settings("pg.local", "route-ca.pem");
    assert_eq!(
        target_with(&s, answers(&["10.0.0.5", "2002:a00:5::1"])),
        Ok(Target::Remote)
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_local_name_is_looked_up_without_blocking() {
    let mut s = Settings::new("localhost", "bitmagnet", "reader");
    s.tls = Tls::PlaintextLoopback;
    assert!(
        matches!(conn::target(&s).await, Ok(Target::Loopback(ips)) if !ips.is_empty() && ips.iter().all(|ip| ip.is_loopback()))
    );
    // Any other name isn't looked up at all.
    let s = tls_settings("db.example.invalid", "route-ca.pem");
    assert_eq!(conn::target(&s).await, Ok(Target::Remote));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_loopback_address_is_tried() {
    // A name that resolves to ::1 first, served on IPv4 only.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let port = listener.local_addr().unwrap().port();
    let addrs: Vec<std::net::IpAddr> = vec!["::1".parse().unwrap(), "127.0.0.1".parse().unwrap()];
    let s = conn::direct(&addrs, port).await.unwrap();
    assert_eq!(s.peer_addr().unwrap().port(), port);
}
