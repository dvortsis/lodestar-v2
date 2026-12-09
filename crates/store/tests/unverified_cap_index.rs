//! X-unverified-cap-index (V16, `docs/decisions/2026-11-23-X-unverified-cap-index.md`):
//! the kept per-network count agrees with the rows through every path
//! that adds or removes an unverified item. The query-plan test is beside
//! the queries, in `src/unverified.rs`.
//!
//! X-unverified-count-heal (`docs/decisions/2026-12-08-X-unverified-count-heal.md`):
//! a kept usenet count that drifted from the rows heals at the real cap,
//! before it can evict below it.
//!
//! X-bt-count-heal (`docs/decisions/2026-12-09-X-bt-count-heal.md`): so do
//! the kept BitTorrent counts, the network's and each source's, at
//! [`BT_CAP`] and [`BT_SOURCE_CAP`].

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::claims::Claims;
use lodestar_store::unverified::{
    BT_CAP, BT_SOURCE_CAP, Network, NewUnverified, PurgeCursor, Put, RECOUNT_EVERY,
    RefiledUnverified, USENET_CAP, UsenetKey,
};
use lodestar_store::{
    Filtered, Held, Prepared, PreparedTorrent, SourceId, SourceState, Store, StoreConfig,
    WriteBatch,
};
use proptest::prelude::*;

const T: i64 = 1_700_000_000;
const KEYS: u8 = 10;
const CODES: lodestar_store::SearchableCodes = lodestar_store::SearchableCodes {
    stage: 5,
    newly: 10,
    delay: 11,
};

fn prepared(store: &Store, n: u8) -> Prepared {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let e: Vec<(Vec<u8>, OwnedValue)> = vec![
        (b"length".to_vec(), OwnedValue::Int(5)),
        (b"name".to_vec(), b(format!("t{n}").as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(16_384)),
        (b"pieces".to_vec(), b(&[0; 20])),
    ];
    let info = Info::parse(&to_vec(&OwnedValue::Dict(e.into_iter().collect()))).unwrap();
    store.preparer().prepare(&info, None).unwrap()
}

fn pt(p: &Prepared, source: SourceId) -> PreparedTorrent<'_> {
    PreparedTorrent {
        torrent: p,
        discovered_at: T,
        metadata_at: T,
        extra_flags: 0,
        source,
        verified: true,
    }
}

fn filtered(hashes: &[[u8; 20]], held: Held) -> Filtered<'_> {
    Filtered {
        hashes,
        rule: "CS-2",
        action: 0,
        held: Some(held),
        sealed: None,
        evidence: &[],
        at: T,
        expires_at: T + 86_400,
        adult_hold: false,
    }
}

fn count(store: &Store, sql: &str) -> i64 {
    store.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

/// Every network's kept count equals its rows, and no network has a kept
/// count without rows other than 0.
fn assert_counts_agree(store: &Store) -> Result<(), TestCaseError> {
    for network in [Network::Bt, Network::Usenet] {
        let rows = count(
            store,
            &format!(
                "SELECT count(*) FROM unverified_items WHERE network = {}",
                network as i64
            ),
        );
        prop_assert_eq!(
            store.unverified_count(network).unwrap(),
            rows as u64,
            "{:?}",
            network
        );
    }
    let off = count(
        store,
        "SELECT count(*) FROM unverified_counts c WHERE n != (
             SELECT count(*) FROM unverified_items u WHERE u.network = c.network)",
    );
    prop_assert_eq!(off, 0);
    let missing = count(
        store,
        "SELECT count(*) FROM (SELECT DISTINCT network FROM unverified_items) u
         WHERE NOT EXISTS (SELECT 1 FROM unverified_counts c WHERE c.network = u.network)",
    );
    prop_assert_eq!(missing, 0);
    Ok(())
}

#[derive(Debug, Clone)]
enum Op {
    /// Source `s` (0 or 1) finds BitTorrent key `n`, with claims or bare.
    FindBt(u8, u8, bool),
    /// Source `s` finds usenet key `n`.
    FindUsenet(u8, u8),
    /// A hold (tombstone, quarantine or floor hash) on key `n`.
    Hold(u8, u8),
    /// The re-judge sweep removes item `n`, holding it or not.
    Refile(u8, bool),
    /// Key `n`'s metadata arrives.
    Promote(u8),
    /// The crawler stores torrent `n`, then a source finds it.
    Crawl(u8),
    /// The usenet tier purged, in steps of `limit`.
    PurgeUsenet(usize),
    /// The second source disabled and purged (once; later finds by it are
    /// skipped).
    PurgeSource,
    /// An item's network changed (BitTorrent to usenet), outside the API.
    Move(u8),
    /// An item deleted outside the API (as the snapshot purge does).
    Delete(u8),
}

fn op() -> impl Strategy<Value = Op> {
    prop_oneof![
        4 => (0..KEYS, 0u8..2, any::<bool>()).prop_map(|(n, s, c)| Op::FindBt(n, s, c)),
        4 => (0..KEYS, 0u8..2).prop_map(|(n, s)| Op::FindUsenet(n, s)),
        1 => (0..KEYS, 0u8..3).prop_map(|(n, h)| Op::Hold(n, h)),
        1 => (0..KEYS, any::<bool>()).prop_map(|(n, h)| Op::Refile(n, h)),
        1 => (0..KEYS).prop_map(Op::Promote),
        1 => (0..KEYS).prop_map(Op::Crawl),
        1 => (1usize..4).prop_map(Op::PurgeUsenet),
        1 => Just(Op::PurgeSource),
        1 => (0..KEYS).prop_map(Op::Move),
        1 => (0..KEYS).prop_map(Op::Delete),
    ]
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(128))]

    /// Whatever the mix of writes, holds, purges, promotions and raw
    /// deletes, each network's kept count is its `count(*)`.
    #[test]
    fn the_kept_count_matches_the_rows(ops in proptest::collection::vec(op(), 1..60)) {
        run(ops)?;
    }
}

/// The case proptest shrank to (X-flake-cap-index-move): a key moved to
/// usenet, found again on BitTorrent, then moved again. The second move
/// would make a second `(usenet, key)` row, which `UNIQUE(network, key)`
/// forbids, so the model skips it rather than ask for an impossible state.
#[test]
fn a_key_found_again_after_a_move_is_not_moved_twice() {
    let store = run(vec![
        Op::FindBt(0, 0, true),
        Op::Move(0),
        Op::FindBt(0, 0, true),
        Op::Move(0),
    ])
    .unwrap();
    // The first move stands and the second was skipped: one row each.
    assert_eq!(store.unverified_count(Network::Bt).unwrap(), 1);
    assert_eq!(store.unverified_count(Network::Usenet).unwrap(), 1);
}

/// Runs `ops` against a fresh store, checking the counts after each one,
/// and returns the store.
fn run(ops: Vec<Op>) -> Result<Store, TestCaseError> {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", T).unwrap();
    let src = [
        store.register_source("nyaa", "1", T).unwrap(),
        store.register_source("prowlarr", "1", T).unwrap(),
    ];
    let mut purged = false;
    let ts: Vec<Prepared> = (0..KEYS).map(|n| prepared(&store, n)).collect();
    let uk: Vec<UsenetKey> = (0..KEYS)
        .map(|n| UsenetKey::new("7", &format!("guid-{n}")).unwrap())
        .collect();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let id_of = |store: &Store, network: Network, key: &[u8]| {
        store.unverified(network, key).unwrap().map(|i| i.id)
    };
    for op in ops {
        match op {
            Op::FindBt(n, s, with) => {
                if s == 1 && purged {
                    continue;
                }
                store
                    .put_unverified(&[NewUnverified {
                        network: Network::Bt,
                        key: &ts[n as usize].info_hash.0,
                        source: src[s as usize],
                        private_source: false,
                        claims: with.then_some(&claims),
                        at: T,
                    }])
                    .unwrap();
            }
            Op::FindUsenet(n, s) => {
                if s == 1 && purged {
                    continue;
                }
                store
                    .put_unverified(&[NewUnverified {
                        network: Network::Usenet,
                        key: uk[n as usize].as_bytes(),
                        source: src[s as usize],
                        private_source: true,
                        claims: Some(&claims),
                        at: T,
                    }])
                    .unwrap();
            }
            Op::Hold(n, how) => {
                let hashes = [ts[n as usize].info_hash.0];
                match how {
                    0 | 1 => {
                        let held = if how == 0 {
                            Held::Tombstone
                        } else {
                            Held::Quarantine
                        };
                        store
                            .write(&WriteBatch {
                                filtered: &[filtered(&hashes, held)],
                                ..WriteBatch::default()
                            })
                            .unwrap();
                    }
                    _ => store.add_cs_hashes(&hashes, 1, T).unwrap(),
                }
            }
            Op::Refile(n, held) => {
                let hashes = [ts[n as usize].info_hash.0];
                let ids = [
                    id_of(&store, Network::Bt, &hashes[0]),
                    id_of(&store, Network::Usenet, uk[n as usize].as_bytes()),
                ];
                let r: Vec<RefiledUnverified<'_>> = ids
                    .into_iter()
                    .flatten()
                    .map(|id| RefiledUnverified {
                        id,
                        filtered: held.then(|| filtered(&hashes, Held::Quarantine)),
                    })
                    .collect();
                store.refile_unverified(&r, || true).unwrap();
            }
            Op::Promote(n) => {
                let p = &ts[n as usize];
                if let Some(id) = id_of(&store, Network::Bt, &p.info_hash.0) {
                    store.promote(id, &pt(p, dht), CODES, T).unwrap();
                }
            }
            Op::Crawl(n) => {
                store
                    .write(&WriteBatch {
                        prepared: &[pt(&ts[n as usize], dht)],
                        ..WriteBatch::default()
                    })
                    .unwrap();
            }
            Op::PurgeUsenet(limit) => {
                let mut after = 0;
                loop {
                    let step = store.purge_network(Network::Usenet, after, limit).unwrap();
                    match step.next {
                        Some(next) => after = next,
                        None => break,
                    }
                }
            }
            Op::PurgeSource => {
                if purged {
                    continue;
                }
                purged = true;
                store
                    .set_source_state(src[1], SourceState::Disabled)
                    .unwrap();
                let mut cursor = PurgeCursor::START;
                loop {
                    let step = store.purge_source(src[1], cursor, 2).unwrap();
                    match step.next {
                        Some(c) => cursor = c,
                        None => break,
                    }
                }
            }
            Op::Move(n) => {
                // A key already moved and then found again has a row on
                // both networks; moving it again would ask for a second
                // `(usenet, key)` row, which `UNIQUE(network, key)` forbids.
                // Skip that key; any other error still fails the test.
                store
                    .connection()
                    .execute(
                        "UPDATE unverified_items SET network = 4 WHERE network = 0 AND key = ?1
                         AND NOT EXISTS (
                             SELECT 1 FROM unverified_items WHERE network = 4 AND key = ?1)",
                        [&ts[n as usize].info_hash.0[..]],
                    )
                    .unwrap();
            }
            Op::Delete(n) => {
                store
                    .connection()
                    .execute(
                        "DELETE FROM unverified_items WHERE key IN (?1, ?2)",
                        [
                            &ts[n as usize].info_hash.0[..],
                            &uk[n as usize].as_bytes()[..],
                        ],
                    )
                    .unwrap();
            }
        }
        assert_counts_agree(&store)?;
    }
    Ok(store)
}

/// The paths one at a time, each checked against `count(*)`: an insert
/// counts once, a sighting of a known key adds nothing, and each kind of
/// removal takes one off.
#[test]
fn each_path_keeps_the_count() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let dht = store.register_source("dht", "1", T).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let ts: Vec<Prepared> = (0..6).map(|n| prepared(&store, n)).collect();
    let uk: Vec<UsenetKey> = (0..3)
        .map(|n| UsenetKey::new("7", &format!("g{n}")).unwrap())
        .collect();
    let items: Vec<NewUnverified<'_>> = ts
        .iter()
        .map(|p| NewUnverified {
            network: Network::Bt,
            key: &p.info_hash.0,
            source: nyaa,
            private_source: false,
            claims: Some(&claims),
            at: T,
        })
        .chain(uk.iter().map(|k| NewUnverified {
            network: Network::Usenet,
            key: k.as_bytes(),
            source: nyaa,
            private_source: true,
            claims: Some(&claims),
            at: T,
        }))
        .collect();
    let counts = |store: &Store| {
        (
            store.unverified_count(Network::Bt).unwrap(),
            store.unverified_count(Network::Usenet).unwrap(),
        )
    };
    assert_eq!(counts(&store), (0, 0), "no rows, no count");
    store.put_unverified(&items).unwrap();
    assert_eq!(counts(&store), (6, 3));
    // Seen again: nothing new.
    store.put_unverified(&items).unwrap();
    assert_eq!(counts(&store), (6, 3));
    // A content-safety hold (the V14 trigger's delete).
    store
        .write(&WriteBatch {
            filtered: &[filtered(&[ts[0].info_hash.0], Held::Tombstone)],
            ..WriteBatch::default()
        })
        .unwrap();
    store.add_cs_hashes(&[ts[1].info_hash.0], 1, T).unwrap();
    assert_eq!(counts(&store), (4, 3));
    // A promotion takes the item out of the tier.
    let id = store.unverified(Network::Bt, &ts[2].info_hash.0).unwrap();
    store
        .promote(id.unwrap().id, &pt(&ts[2], dht), CODES, T)
        .unwrap();
    assert_eq!(counts(&store), (3, 3));
    // The re-judge sweep.
    let id = store
        .unverified(Network::Bt, &ts[3].info_hash.0)
        .unwrap()
        .unwrap()
        .id;
    store
        .refile_unverified(&[RefiledUnverified { id, filtered: None }], || true)
        .unwrap();
    assert_eq!(counts(&store), (2, 3));
    // The tier purge.
    let step = store.purge_network(Network::Usenet, 0, 2).unwrap();
    assert_eq!(counts(&store), (2, 1));
    store
        .purge_network(Network::Usenet, step.next.unwrap(), 2)
        .unwrap();
    assert_eq!(counts(&store), (2, 0));
    // A network change moves the count.
    store
        .connection()
        .execute(
            "UPDATE unverified_items SET network = 4 WHERE key = ?1",
            [&ts[4].info_hash.0[..]],
        )
        .unwrap();
    assert_eq!(counts(&store), (1, 1));
    // The source purge.
    store.set_source_state(nyaa, SourceState::Disabled).unwrap();
    let mut cursor = PurgeCursor::START;
    while let Some(c) = store.purge_source(nyaa, cursor, 1).unwrap().next {
        cursor = c;
    }
    assert_eq!(counts(&store), (0, 0));
    assert_eq!(count(&store, "SELECT count(*) FROM unverified_items"), 0);
}

/// Usenet finds of `keys`, from `source`.
fn usenet_finds<'a>(
    keys: &'a [UsenetKey],
    source: SourceId,
    claims: &'a Claims,
) -> Vec<NewUnverified<'a>> {
    keys.iter()
        .map(|k| NewUnverified {
            network: Network::Usenet,
            key: k.as_bytes(),
            source,
            private_source: true,
            claims: Some(claims),
            at: T,
        })
        .collect()
}

fn usenet_keys(range: std::ops::Range<u32>) -> Vec<UsenetKey> {
    range
        .map(|n| UsenetKey::new("7", &format!("heal-{n}")).unwrap())
        .collect()
}

fn force_usenet_count(store: &Store, n: i64) {
    store
        .connection()
        .execute(
            "INSERT INTO unverified_counts (network, n) VALUES (4, ?1)
             ON CONFLICT (network) DO UPDATE SET n = excluded.n",
            [n],
        )
        .unwrap();
}

fn kept_usenet(store: &Store) -> i64 {
    count(store, "SELECT n FROM unverified_counts WHERE network = 4")
}

fn usenet_rows(store: &Store) -> i64 {
    count(
        store,
        "SELECT count(*) FROM unverified_items WHERE network = 4",
    )
}

/// At the real cap: a kept usenet count that drifted over [`USENET_CAP`]
/// (a write the triggers missed) is recounted by the next write that adds
/// an item, before it evicts anything. Trusted, it would have evicted a
/// whole step, the write's own item with it. BitTorrent's count is left
/// alone.
#[test]
fn a_usenet_count_forced_over_the_cap_heals_before_it_evicts() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let src = store.register_source("prowlarr", "1", T).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let keys = usenet_keys(0..4);
    let p = prepared(&store, 0);
    store
        .put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &p.info_hash.0,
            source: nyaa,
            private_source: false,
            claims: Some(&claims),
            at: T,
        }])
        .unwrap();
    store
        .put_unverified(&usenet_finds(&keys[..3], src, &claims))
        .unwrap();
    let over = USENET_CAP as i64 + 50;
    force_usenet_count(&store, over);
    // Seen again: nothing added, nothing evicted, nothing counted.
    store
        .put_unverified(&usenet_finds(&keys[..1], src, &claims))
        .unwrap();
    assert_eq!((kept_usenet(&store), usenet_rows(&store)), (over, 3));
    let put = store
        .put_unverified(&usenet_finds(&keys[3..], src, &claims))
        .unwrap();
    assert!(matches!(put[..], [Put::New(_)]), "{put:?}");
    assert_eq!((kept_usenet(&store), usenet_rows(&store)), (4, 4));
    assert_eq!(store.unverified_count(Network::Usenet).unwrap(), 4);
    assert_eq!(store.unverified_count(Network::Bt).unwrap(), 1);
}

/// At the real cap: a drift that leaves the count under the cap (too high
/// or too low) is left alone until a write's new usenet items pass a
/// multiple of [`RECOUNT_EVERY`] in the store's id sequence; that write
/// recounts. A correct count stays as it is across a mark.
#[test]
fn a_usenet_drift_under_the_cap_heals_at_a_recount_mark() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let src = store.register_source("prowlarr", "1", T).unwrap();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let keys = usenet_keys(0..8);
    let jump = |store: &Store| {
        store
            .connection()
            .execute(
                "UPDATE id_seq SET next = (next / ?1 + 1) * ?1",
                [RECOUNT_EVERY],
            )
            .unwrap();
    };
    store
        .put_unverified(&usenet_finds(&keys[..2], src, &claims))
        .unwrap();
    // A correct count across a mark: still the rows.
    jump(&store);
    store
        .put_unverified(&usenet_finds(&keys[2..3], src, &claims))
        .unwrap();
    assert_eq!((kept_usenet(&store), usenet_rows(&store)), (3, 3));
    for (forced, k) in [(1_000, 3), (-2, 5)] {
        force_usenet_count(&store, forced);
        let rows = usenet_rows(&store);
        // No mark passed: left as it is.
        store
            .put_unverified(&usenet_finds(&keys[k..k + 1], src, &claims))
            .unwrap();
        assert_eq!(
            (kept_usenet(&store), usenet_rows(&store)),
            (forced + 1, rows + 1)
        );
        // The next new item passes a mark: the count is the rows again.
        jump(&store);
        store
            .put_unverified(&usenet_finds(&keys[k + 1..k + 2], src, &claims))
            .unwrap();
        assert_eq!(
            (kept_usenet(&store), usenet_rows(&store)),
            (rows + 2, rows + 2)
        );
    }
}

/// BitTorrent finds of `keys`, from `source`.
fn bt_finds<'a>(
    keys: &'a [[u8; 20]],
    source: SourceId,
    claims: &'a Claims,
) -> Vec<NewUnverified<'a>> {
    keys.iter()
        .map(|k| NewUnverified {
            network: Network::Bt,
            key: k,
            source,
            private_source: false,
            claims: Some(claims),
            at: T,
        })
        .collect()
}

fn bt_keys(range: std::ops::Range<u32>) -> Vec<[u8; 20]> {
    range
        .map(|n| {
            let mut k = [0xb7; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            k
        })
        .collect()
}

/// Sets the network's kept BitTorrent count and `source`'s, as a write
/// the triggers missed would leave them.
fn force_bt_counts(store: &Store, network: i64, source: (SourceId, i64)) {
    let conn = store.connection();
    conn.execute(
        "INSERT INTO unverified_counts (network, n) VALUES (0, ?1)
         ON CONFLICT (network) DO UPDATE SET n = excluded.n",
        [network],
    )
    .unwrap();
    conn.execute(
        "INSERT INTO unverified_source_counts (network, source_id, n) VALUES (0, ?1, ?2)
         ON CONFLICT (network, source_id) DO UPDATE SET n = excluded.n",
        [i64::from(source.0.get()), source.1],
    )
    .unwrap();
}

/// The network's kept BitTorrent count and `source`'s.
fn kept_bt(store: &Store, source: SourceId) -> (i64, i64) {
    (
        count(store, "SELECT n FROM unverified_counts WHERE network = 0"),
        count(
            store,
            &format!(
                "SELECT n FROM unverified_source_counts WHERE network = 0 AND source_id = {}",
                source.get()
            ),
        ),
    )
}

/// The network's BitTorrent rows and `source`'s.
fn bt_rows(store: &Store, source: SourceId) -> (i64, i64) {
    (
        count(
            store,
            "SELECT count(*) FROM unverified_items WHERE network = 0",
        ),
        count(
            store,
            &format!(
                "SELECT count(*) FROM unverified_items WHERE network = 0 AND source_id = {}",
                source.get()
            ),
        ),
    )
}

/// At the real caps: kept BitTorrent counts that drifted over [`BT_CAP`]
/// and [`BT_SOURCE_CAP`] are recounted before a write trusts them. The
/// source's is checked by any write that puts the source's items, the
/// network's by the next that adds one; trusted, each would have evicted
/// every item. The usenet count is left alone.
#[test]
fn a_bt_count_forced_over_the_cap_heals_before_it_evicts() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let src = store.register_source("prowlarr", "1", T).unwrap();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let keys = bt_keys(0..4);
    store
        .put_unverified(&usenet_finds(&usenet_keys(0..1), src, &claims))
        .unwrap();
    store
        .put_unverified(&bt_finds(&keys[..3], nyaa, &claims))
        .unwrap();
    let (over, over_source) = (BT_CAP as i64 + 50, BT_SOURCE_CAP as i64 + 50);
    force_bt_counts(&store, over, (nyaa, over_source));
    // Seen again: the source's cap recounts; the network's doesn't run.
    let (_, evicted) = store
        .put_unverified_counted(&bt_finds(&keys[..1], nyaa, &claims))
        .unwrap();
    assert_eq!(evicted.cap_source + evicted.cap_total, 0);
    assert_eq!(kept_bt(&store, nyaa), (over, 3));
    assert_eq!(bt_rows(&store, nyaa), (3, 3));
    force_bt_counts(&store, over, (nyaa, over_source));
    let (put, evicted) = store
        .put_unverified_counted(&bt_finds(&keys[3..], nyaa, &claims))
        .unwrap();
    assert!(matches!(put[..], [Put::New(_)]), "{put:?}");
    assert_eq!(evicted.cap_source + evicted.cap_total, 0);
    assert_eq!(kept_bt(&store, nyaa), (4, 4));
    assert_eq!(bt_rows(&store, nyaa), (4, 4));
    assert_eq!(store.unverified_count(Network::Usenet).unwrap(), 1);
}

/// At the real caps: a BitTorrent drift that leaves the counts under the
/// caps (too high or too low) is left alone until a write's new items
/// pass a multiple of [`RECOUNT_EVERY`] in the store's id sequence; that
/// write recounts the network's count and the source's. Correct counts
/// stay as they are across a mark.
#[test]
fn a_bt_drift_under_the_cap_heals_at_a_recount_mark() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    let nyaa = store.register_source("nyaa", "1", T).unwrap();
    let claims = Claims {
        name: Some("x".into()),
        ..Claims::default()
    };
    let keys = bt_keys(0..8);
    let jump = |store: &Store| {
        store
            .connection()
            .execute(
                "UPDATE id_seq SET next = (next / ?1 + 1) * ?1",
                [RECOUNT_EVERY],
            )
            .unwrap();
    };
    store
        .put_unverified(&bt_finds(&keys[..2], nyaa, &claims))
        .unwrap();
    jump(&store);
    store
        .put_unverified(&bt_finds(&keys[2..3], nyaa, &claims))
        .unwrap();
    assert_eq!(kept_bt(&store, nyaa), (3, 3));
    for (forced, k) in [(1_000, 3), (-2, 5)] {
        force_bt_counts(&store, forced, (nyaa, forced));
        let (rows, _) = bt_rows(&store, nyaa);
        // No mark passed: left as they are.
        store
            .put_unverified(&bt_finds(&keys[k..k + 1], nyaa, &claims))
            .unwrap();
        assert_eq!(kept_bt(&store, nyaa), (forced + 1, forced + 1));
        assert_eq!(bt_rows(&store, nyaa), (rows + 1, rows + 1));
        // The next new item passes a mark: both counts are the rows.
        jump(&store);
        store
            .put_unverified(&bt_finds(&keys[k + 1..k + 2], nyaa, &claims))
            .unwrap();
        assert_eq!(kept_bt(&store, nyaa), (rows + 2, rows + 2));
        assert_eq!(bt_rows(&store, nyaa), (rows + 2, rows + 2));
    }
}
