//! M8-PURGE, part 1: the purge audit's executable half for the source
//! kinds (architecture §18.1, §18.9; owner decisions §2.16, §2.17, §2.21).
//! `docs/gates/v1/audits/purge.md` maps each row of the audit to a test
//! here or to the existing test that already proves it.
//!
//! **One store, every surface.** The fixture is one store file, written
//! by one connection that the purge job, the user-data routes and the
//! search indexer share, and read by the routes through a reader of
//! their own, as the server runs them. It holds one source of each kind
//! (the DHT, a feed, an importer, an Account source and an External
//! enrichment service), each with items only it found, an item it shares
//! with the others, its claims, its plugin state, a queued key, its
//! settings, consent record and credentials, and the user's own records
//! (an alert, a collection entry, a mark) on the items it alone found.
//!
//! **The real purge job.** `POST /sources/{id}/purge` runs through the
//! router, as the dialog starts it: the job, its password check and its
//! progress are the API's own. The running process (`OpsApi`) is a fake
//! whose purge calls are the store's own (`begin_source_purge`,
//! `purge_source`, `finish_source_purge`), on the shared connection. The
//! binary's `Ops` wiring of the same calls, and the pipeline's stop of the
//! source, are tested in `crates/lodestar/src/ops/tests.rs`
//! (`the_purge_preview_counts_what_the_purge_removes`) and
//! `crates/pipeline/tests/control.rs`
//! (`a_purge_stops_the_source_survives_a_crash_and_finishes_when_run_again`).
//!
//! **What "reachable" means.** Every item has a marker word no other item
//! has. Before a purge, each test shows the marker it checks is served (so
//! its absence after is meaningful), then that no surface serves it after:
//! session search, detail and files, an API key's search and detail,
//! Torznab, export, the saved-search feed and the alerts list. The index
//! is caught up after the purge with the same indexer, as the server's
//! indexer would; the routes are checked before it catches up as well.
//!
//! Every wait is a condition polled with a deadline (no fixed sleeps).

#[path = "support/purge.rs"]
mod purge;

use purge::*;

#[tokio::test]
async fn a_feed_source_purge_leaves_nothing_of_its_own_on_any_surface() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.feed_only.hash.as_str()];
    // Before: each marker is served somewhere, so its absence is a result.
    let before = f.surfaces(&c, mark::FEED_ONLY, &hashes).await;
    assert_eq!(
        served(&before, mark::FEED_ONLY).len(),
        SURFACES,
        "{before_seen:?}",
        before_seen = served(&before, mark::FEED_ONLY)
    );
    let detail = f.surfaces(&c, mark::FEED_CLAIM, &[&f.shared.hash]).await;
    assert!(!served(&detail, mark::FEED_CLAIM).is_empty());
    // The unverified tier isn't served by any route on main; it's checked in
    // the store.
    let unverified = |f: &Fixture| -> i64 {
        f.store
            .lock()
            .unwrap()
            .connection()
            .query_row(
                "SELECT count(*) FROM unverified_items WHERE key = ?1",
                [&[0x5a_u8; 20][..]],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(unverified(&f), 1);
    // No route serves an unverified item: `verified:no` finds nothing,
    // for the session or a key.
    for headers in [
        [(header::COOKIE, c.cookie.as_str())],
        [(header::HeaderName::from_static("x-api-key"), c.key.as_str())],
    ] {
        let r = f.get("/api/v1/search?q=verified:no", &headers).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        assert_eq!(r.json()["hits"], json!([]), "{}", r.text);
    }

    let job = f.purge(&c, FEED).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_eq!(job["purge"]["unverified_deleted"], 1, "{job}");
    assert_eq!(unverified(&f), 0, "the item only it reported is gone");
    assert_eq!(f.source_state(FEED), SourceState::Purged);
    assert_records_gone(&f, FEED);
    assert_user_records_gone(&f, f.feed_only.id);
    // The shared torrent stays (§18.1).
    let bit = 1 << FEED;
    assert_eq!(f.sources_of(f.shared.id) & bit, 0);
    assert_ne!(f.sources_of(f.shared.id), 0);

    // Checked before the index has passed the purge, and after.
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let mut answers = f.surfaces(&c, mark::FEED_ONLY, &hashes).await;
        answers.extend(f.surfaces(&c, mark::FEED_CLAIM, &[&f.shared.hash]).await);
        assert_gone(&answers, &[mark::FEED_ONLY, mark::FEED_CLAIM], &hashes);
    }
    // The others' data is untouched.
    let kept = f.surfaces(&c, mark::SHARED, &[&f.shared.hash]).await;
    assert_eq!(
        served(&kept, mark::SHARED).len(),
        SURFACES,
        "{:?}",
        served(&kept, mark::SHARED)
    );
    assert!(!served(&kept, mark::ACCOUNT_CLAIM).is_empty());
    for other in [IMPORTER, ACCOUNT, EXTERNAL] {
        let store = f.store.lock().unwrap();
        let id = SourceId::new(other).unwrap();
        assert_eq!(
            store.plugin_state(id, "cursor").unwrap().as_deref(),
            Some(mark::STATE)
        );
    }
}

#[tokio::test]
async fn an_account_source_purge_drops_its_credentials_and_private_finds() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.account_only.hash.as_str()];
    // Before: the private find and claim are the session's alone (§18.7).
    let before = f.surfaces(&c, mark::ACCOUNT_ONLY, &hashes).await;
    let seen = served(&before, mark::ACCOUNT_ONLY);
    // Search, alerts, collection, detail and files: never a key's.
    assert_eq!(seen.len(), 5, "{seen:?}");
    assert!(seen.iter().all(|s| s.starts_with("session")), "{seen:?}");
    let claim = f.surfaces(&c, mark::ACCOUNT_CLAIM, &[&f.shared.hash]).await;
    let seen = served(&claim, mark::ACCOUNT_CLAIM);
    assert!(
        !seen.is_empty() && seen.iter().all(|s| s.starts_with("session")),
        "{seen:?}"
    );
    assert_eq!(
        f.store
            .lock()
            .unwrap()
            .source_secret("prowlarr", "api_key")
            .unwrap()
            .as_deref(),
        Some(mark::SECRET)
    );

    let job = f.purge(&c, ACCOUNT).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_records_gone(&f, ACCOUNT);
    assert_eq!(
        f.store
            .lock()
            .unwrap()
            .source_secret("prowlarr", "api_key")
            .unwrap(),
        None
    );
    assert_user_records_gone(&f, f.account_only.id);
    assert_eq!(f.sources_of(f.shared.id) & (1 << ACCOUNT), 0);
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let mut answers = f.surfaces(&c, mark::ACCOUNT_ONLY, &hashes).await;
        answers.extend(f.surfaces(&c, mark::ACCOUNT_CLAIM, &[&f.shared.hash]).await);
        assert_gone(
            &answers,
            &[mark::ACCOUNT_ONLY, mark::ACCOUNT_CLAIM],
            &hashes,
        );
    }
}

#[tokio::test]
async fn an_importer_source_purge_removes_what_only_it_imported() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.import_only.hash.as_str()];
    // An import is served to a key and to Torznab, not only the session.
    let before = f.surfaces(&c, mark::IMPORT_ONLY, &hashes).await;
    let seen = served(&before, mark::IMPORT_ONLY);
    assert_eq!(seen.len(), SURFACES, "{seen:?}");

    let job = f.purge(&c, IMPORTER).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_records_gone(&f, IMPORTER);
    assert_user_records_gone(&f, f.import_only.id);
    assert_eq!(
        f.count(
            "SELECT count(*) FROM torrents WHERE id = ?1",
            f.import_only.id
        ),
        0
    );
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let answers = f.surfaces(&c, mark::IMPORT_ONLY, &hashes).await;
        assert_gone(&answers, &[mark::IMPORT_ONLY], &hashes);
    }
}

#[tokio::test]
async fn an_external_service_purge_takes_its_answer_and_marks_the_record() {
    let f = fixture();
    let c = f.callers().await;
    // The record the enrichment backfill derived from the answer.
    f.store
        .lock()
        .unwrap()
        .connection()
        .execute(
            "INSERT INTO torrent_parsed (torrent_id, parser_ver, data) VALUES (?1, 7, x'00')",
            [f.shared.id],
        )
        .unwrap();
    let before = f
        .surfaces(&c, mark::EXTERNAL_TITLE, &[&f.shared.hash])
        .await;
    let detail = format!("session /api/v1/torrents/{} (200 OK)", f.shared.hash);
    assert!(
        served(&before, mark::EXTERNAL_TITLE).contains(&detail),
        "{:?}",
        served(&before, mark::EXTERNAL_TITLE)
    );
    let logged = |f: &Fixture| {
        f.count(
            "SELECT count(*) FROM reindex_log WHERE torrent_id = ?1",
            f.shared.id,
        )
    };
    let log_before = logged(&f);

    let job = f.purge(&c, EXTERNAL).await;
    // It found nothing, so it deletes and keeps no torrent.
    assert_eq!(job["purge"]["torrents_deleted"], 0, "{job}");
    assert_eq!(job["purge"]["kept"], 0, "{job}");
    assert_records_gone(&f, EXTERNAL);
    // The torrent it answered for is derived and indexed again.
    assert_eq!(
        f.count(
            "SELECT parser_ver FROM torrent_parsed WHERE torrent_id = ?1",
            f.shared.id
        ),
        0
    );
    assert!(
        logged(&f) > log_before,
        "the purge logs the torrent for the index"
    );
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let after = f
            .surfaces(&c, mark::EXTERNAL_TITLE, &[&f.shared.hash])
            .await;
        assert_gone(&after, &[mark::EXTERNAL_TITLE], &[]);
    }
    // The torrent itself and the other sources' claims stay.
    let kept = f.surfaces(&c, mark::SHARED, &[&f.shared.hash]).await;
    assert!(served(&kept, mark::FEED_CLAIM).contains(&detail));
    assert!(served(&kept, mark::ACCOUNT_CLAIM).contains(&detail));
}

#[tokio::test]
async fn a_dht_purge_keeps_what_other_sources_found() {
    let f = fixture();
    let c = f.callers().await;
    let hashes = [f.dht_only.hash.as_str()];
    let before = f.surfaces(&c, mark::DHT_ONLY, &hashes).await;
    assert_eq!(served(&before, mark::DHT_ONLY).len(), SURFACES);

    let job = f.purge(&c, DHT).await;
    assert_eq!(job["purge"]["torrents_deleted"], 1, "{job}");
    assert_eq!(job["purge"]["kept"], 1, "{job}");
    assert_eq!(f.source_state(DHT), SourceState::Purged);
    assert_user_records_gone(&f, f.dht_only.id);
    assert_eq!(f.sources_of(f.shared.id) & 1, 0);
    assert_records_gone(&f, DHT);
    for caught_up in [false, true] {
        if caught_up {
            f.catch_up();
        }
        let answers = f.surfaces(&c, mark::DHT_ONLY, &hashes).await;
        assert_gone(&answers, &[mark::DHT_ONLY], &hashes);
    }
    // Every other source's finds stay served, on every surface that
    // takes no hash.
    for m in [mark::FEED_ONLY, mark::SHARED, mark::IMPORT_ONLY] {
        let a = f.surfaces(&c, m, &[]).await;
        assert_eq!(
            served(&a, m).len(),
            SURFACES - 4,
            "{m}: {:?}",
            served(&a, m)
        );
    }
}

/// A purged source stays purged: what it sends late isn't written.
#[tokio::test]
async fn a_purged_source_writes_nothing_more() {
    let f = fixture();
    let c = f.callers().await;
    f.purge(&c, FEED).await;
    let mut store = f.store.lock().unwrap();
    let feed = SourceId::new(FEED).unwrap();
    // Its late finds are refused or dropped.
    let late = [0x7b; 20];
    let _ = store.put_unverified(&[NewUnverified {
        network: Network::Bt,
        key: &late,
        source: feed,
        private_source: false,
        claims: Some(&named("Qxlatefind Item")),
        at: T + 2000,
    }]);
    let _ = store.put_claims(f.shared.id, feed, &named("Qxlateclaim"), false);
    let _ = store.set_plugin_state(feed, "cursor", Some(b"late"));
    store
        .save_fetch_queue(&[QueuedKey {
            info_hash: lodestar_metainfo::InfoHash(late),
            source: feed,
            cohort: 0,
            strategy: 0,
            priority: 0,
            attempts: 0,
            private_source: false,
            held: None,
        }])
        .unwrap();
    let conn = store.connection();
    for sql in [
        "SELECT count(*) FROM unverified_items WHERE source_id = ?1",
        "SELECT count(*) FROM torrent_claims WHERE source_id = ?1",
        "SELECT count(*) FROM source_state WHERE source_id = ?1",
        "SELECT count(*) FROM fetch_queue WHERE source = ?1",
    ] {
        let n: i64 = conn.query_row(sql, [FEED], |r| r.get(0)).unwrap();
        assert_eq!(n, 0, "{sql}");
    }
}
