//! A hybrid swarm's two hashes are held as one ([`crate::pairs`]): only a
//! dict verified on this node records a pair; a hold under either hash
//! reaches what's stored, unverified or a candidate under the other, on
//! every path that adds a hold and in the start-up sweep; a write under a
//! held hash's partner is held; a release lifts the copy the partner was
//! given; and a dropping list's put-aside reaches the partner too.

use rusqlite::params;

use super::floor_tests::{
    T, count, failing, held_under, hold_row, hybrid, is_stored, keyed_by, list, reindexed, store,
    stored, unstored_left, unstored_tables, updated,
};
use crate::{Inserted, NewTorrent, PreparedTorrent, SourceId, Store, WriteBatch, flags, pairs};

/// A v1-only info dict: its raw bytes and hash.
fn plain(name: &str) -> (Vec<u8>, [u8; 20]) {
    use lodestar_bencode::{OwnedValue, to_vec};
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let raw = to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(5)),
            (b"name".to_vec(), b(name.as_bytes())),
            (b"piece length".to_vec(), OwnedValue::Int(16_384)),
            (b"pieces".to_vec(), b(&[0; 20])),
        ]
        .into_iter()
        .collect(),
    ));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    (raw.clone(), info.primary_hash().0)
}

/// Writes `raw` as a fetch with `extra_flags`, prepared by `worker` (0:
/// this node), at the store's lists epoch.
fn fetched(s: &mut Store, raw: &[u8], extra_flags: i64, worker: u32) -> Inserted {
    let info = lodestar_metainfo::Info::parse(raw).unwrap();
    let p = s.preparer().prepare(&info, Some(raw)).unwrap();
    let pt = PreparedTorrent {
        torrent: &p,
        discovered_at: 1,
        metadata_at: 1,
        extra_flags,
        source: SourceId::new(0).unwrap(),
        verified: true,
    };
    let by = [worker];
    let epoch = s.lists_epoch().unwrap();
    s.write(&WriteBatch {
        prepared: std::slice::from_ref(&pt),
        prepared_by: if worker == 0 { &[] } else { &by },
        lists_epoch: Some(epoch),
        ..WriteBatch::default()
    })
    .unwrap()
    .prepared[0]
}

fn pair_count(s: &Store) -> i64 {
    count(s, "SELECT count(*) FROM swarm_pairs")
}

fn waiting(s: &Store, id: i64) -> bool {
    let fl: i64 = s
        .conn
        .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
            r.get(0)
        })
        .unwrap();
    fl & flags::LIST_PENDING != 0
}

#[test]
fn only_a_dict_verified_here_records_a_pair() {
    let mut s = store();
    let (raw, x, y) = hybrid("verified");
    assert!(matches!(fetched(&mut s, &raw, 0, 0), Inserted::New(_)));
    assert_eq!(pairs::partners(&s.conn, &x).unwrap(), [y]);
    assert_eq!(pairs::partners(&s.conn, &y).unwrap(), [x]);

    // A remote worker's word, a dict that came without its bytes, and a
    // single hash record nothing.
    let mut s = store();
    let (raw, ..) = hybrid("remote");
    fetched(&mut s, &raw, flags::REMOTE_UNVERIFIED, 3);
    let (raw, ..) = hybrid("unverified");
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    s.insert(&[NewTorrent {
        info: &info,
        raw_info: None,
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: flags::IMPORTED,
        source: SourceId::new(0).unwrap(),
    }])
    .unwrap();
    let (raw, _) = plain("single");
    fetched(&mut s, &raw, 0, 0);
    assert_eq!(pair_count(&s), 0);
}

/// Every hold kind, under either hash of a pair, removes what's stored
/// under the other (as its v1 hash or its truncated v2 hash) and the
/// unverified items and candidates keyed by it, each logged for the
/// indexer.
#[test]
fn a_hold_on_either_hash_reaches_the_others_rows() {
    for how in ["tombstone", "quarantine", "floor", "list"] {
        for side in 0..2 {
            let mut s = store();
            unstored_tables(&s);
            let (x, y) = ([0x41u8; 20], [0x42u8; 20]);
            pairs::record(&s.conn, &[x, y]).unwrap();
            let (held, other) = if side == 0 { (x, y) } else { (y, x) };
            let ids = [stored(&s, [0xee; 20], Some(other)), stored(&s, other, None)];
            let free = stored(&s, [0xef; 20], None);
            keyed_by(&s, other);
            match how {
                "tombstone" | "quarantine" => {
                    let table = if how == "tombstone" {
                        "tombstones"
                    } else {
                        "quarantine"
                    };
                    hold_row(&s, table, held);
                    // The row's own triggers take the unstored rows; the
                    // sweep takes what's stored.
                    assert_eq!(unstored_left(&s), (0, 0), "{how} {side}");
                    s.sweep_held_stored().unwrap();
                }
                "floor" => s.add_cs_hashes(&[held], 1, T).unwrap(),
                _ => {
                    let l = list(&mut s, true);
                    updated(&mut s, l, &[held]);
                }
            }
            let what = format!("{how} {side}");
            assert!(ids.iter().all(|id| !is_stored(&s, *id)), "{what}");
            assert!(is_stored(&s, free), "{what}");
            let logged = reindexed(&s);
            assert!(ids.iter().all(|id| logged.contains(id)), "{what}");
            assert_eq!(unstored_left(&s), (0, 0), "{what}");
        }
    }
}

/// The start-up sweep finds what's under a held hash's partner whichever
/// side it walks, the unverified items and candidates included.
#[test]
fn the_sweep_reaches_a_partner_from_either_side() {
    for by_torrent in [false, true] {
        for by_row in [false, true] {
            let mut s = store();
            unstored_tables(&s);
            let (x, y) = ([0x43u8; 20], [0x44u8; 20]);
            pairs::record(&s.conn, &[x, y]).unwrap();
            hold_row(&s, "tombstones", x);
            // Rows written after the hold's triggers ran.
            let id = stored(&s, [0xee; 20], Some(y));
            keyed_by(&s, y);
            let lists = crate::floor::list_hashes(&s.conn).unwrap();
            let swept = s.sweep_held_stored_by(by_torrent, by_row, &lists).unwrap();
            let what = format!("{by_torrent} {by_row}");
            assert_eq!(swept.deleted, [id], "{what}");
            assert_eq!(unstored_left(&s), (0, 0), "{what}");
        }
    }
}

/// A torrent whose own hash is paired with a held one is held: nothing
/// is stored, by a fetch or an import's write.
#[test]
fn a_write_under_a_held_hashs_partner_is_held() {
    for how in ["tombstone", "quarantine", "floor", "list"] {
        for path in ["prepared", "torrents"] {
            let mut s = store();
            let (raw, h) = plain(&format!("{how}{path}"));
            let z = [0x51u8; 20];
            pairs::record(&s.conn, &[h, z]).unwrap();
            match how {
                "tombstone" => hold_row(&s, "tombstones", z),
                "quarantine" => hold_row(&s, "quarantine", z),
                "floor" => s.add_cs_hashes(&[z], 1, T).unwrap(),
                _ => {
                    let l = list(&mut s, true);
                    updated(&mut s, l, &[z]);
                }
            }
            let got = if path == "prepared" {
                fetched(&mut s, &raw, 0, 0)
            } else {
                let info = lodestar_metainfo::Info::parse(&raw).unwrap();
                s.insert(&[NewTorrent {
                    info: &info,
                    raw_info: None,
                    discovered_at: 1,
                    metadata_at: 1,
                    extra_flags: flags::IMPORTED,
                    source: SourceId::new(0).unwrap(),
                }])
                .unwrap()[0]
            };
            assert!(matches!(got, Inserted::Held), "{how} {path}");
            assert_eq!(
                count(&s, "SELECT count(*) FROM torrents"),
                0,
                "{how} {path}"
            );
        }
    }
}

/// A floor addition that fails after its delete keeps neither change: the
/// partner's row and the floor are as they were.
#[test]
fn a_failed_floor_add_keeps_the_partners_row() {
    let mut s = store();
    let (x, y) = ([0x45u8; 20], [0x46u8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    let id = stored(&s, [0xee; 20], Some(y));
    assert!(failing(|| s.add_cs_hashes(&[x], 1, T)).is_err());
    assert!(is_stored(&s, id));
    assert_eq!(count(&s, "SELECT count(*) FROM cs_hashes"), 0);
}

/// Releasing a hold, by hash, in a batch, by its row or by its rule's
/// hashes, lifts the copy a held hybrid gave its other hash: neither
/// stays held, and the releases that report free hashes report both.
#[test]
fn a_release_lifts_the_copy_its_partner_was_given() {
    for how in ["release", "many", "rows", "rule hashes"] {
        let mut s = store();
        let (raw, x, y) = hybrid(&format!("released {how}"));
        hold_row(&s, "quarantine", x);
        assert!(matches!(fetched(&mut s, &raw, 0, 0), Inserted::Held));
        assert!(held_under(&s, y), "{how}: the copy");
        let mut free = match how {
            "release" => {
                assert!(s.release(&x).unwrap());
                vec![x, y]
            }
            "many" => {
                assert_eq!(s.release_many(&[x]).unwrap(), [true]);
                vec![x, y]
            }
            "rows" => s
                .release_rows(&[crate::HoldRow {
                    hash: x,
                    rule: "P-1".into(),
                    at: 1,
                    sealed: None,
                }])
                .unwrap(),
            _ => {
                let mut out = Vec::new();
                s.release_rule_hashes("P-1", &[x], |h| out.extend_from_slice(h))
                    .unwrap();
                out
            }
        };
        free.sort();
        let mut want = vec![x, y];
        want.sort();
        assert_eq!(free, want, "{how}");
        assert!(!held_under(&s, x) && !held_under(&s, y), "{how}");
    }
}

/// A release leaves a partner held by a hold of its own, and doesn't
/// call the released hash free while it is.
#[test]
fn a_release_leaves_a_partners_own_hold() {
    let mut s = store();
    let (x, y) = ([0x47u8; 20], [0x48u8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    hold_row(&s, "quarantine", x);
    s.conn
        .execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (?1, 'P-2', 5)",
            [&y[..]],
        )
        .unwrap();
    let free = s
        .release_rows(&[crate::HoldRow {
            hash: x,
            rule: "P-1".into(),
            at: 1,
            sealed: None,
        }])
        .unwrap();
    assert!(free.is_empty());
    assert!(held_under(&s, y));
}

/// A dropping list that isn't part of the floor puts aside what's stored
/// under a listed hash's partner, as under the hash.
#[test]
fn a_list_puts_aside_what_is_under_a_listed_hashs_partner() {
    let mut s = store();
    let (x, y) = ([0x49u8; 20], [0x4au8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    let id = stored(&s, [0xee; 20], Some(y));
    let free = stored(&s, [0xef; 20], None);
    let l = list(&mut s, false);
    updated(&mut s, l, &[x]);
    assert!(waiting(&s, id));
    assert!(!waiting(&s, free));
}

/// A write of a torrent paired with a hash it doesn't carry waits to be
/// judged with that hash, even when its engine is current; one that
/// carries all its pair's hashes doesn't.
#[test]
fn a_write_paired_outside_its_own_hashes_waits_to_be_judged() {
    let mut s = store();
    let (raw, h) = plain("paired");
    pairs::record(&s.conn, &[h, [0x52; 20]]).unwrap();
    let Inserted::New(id) = fetched(&mut s, &raw, 0, 0) else {
        panic!("stored");
    };
    assert!(waiting(&s, id));
    let (raw, ..) = hybrid("whole");
    let Inserted::New(id) = fetched(&mut s, &raw, 0, 0) else {
        panic!("stored");
    };
    assert!(!waiting(&s, id));
    assert_eq!(
        s.swarm_partners(&[h]).unwrap(),
        [[0x52; 20]],
        "what its judgment reads"
    );
}

/// A pair's rows are hashes only, and a delete through `delete_torrents`
/// (Report) reaches the partner's row too.
#[test]
fn a_report_deletes_under_the_partner_too() {
    let mut s = store();
    let (x, y) = ([0x4bu8; 20], [0x4cu8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    let id = stored(&s, [0xee; 20], Some(y));
    assert_eq!(s.delete_torrents(&[x]).unwrap(), [id]);
    let cols: Vec<String> = s
        .conn
        .prepare("SELECT name FROM pragma_table_info('swarm_pairs') ORDER BY cid")
        .unwrap()
        .query_map(params![], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(cols, ["v1", "v2"]);
}

/// What intake asks: a hash paired with a held one (a tombstone, a
/// quarantine row, the floor or a floor-marked list) reads as held, and
/// from a start every such partner is listed to refuse.
#[test]
fn intake_reads_a_held_hashs_partner_as_held() {
    for how in ["tombstone", "quarantine", "floor", "list"] {
        let mut s = store();
        let (x, y, free) = ([0x61u8; 20], [0x62u8; 20], [0x63u8; 20]);
        pairs::record(&s.conn, &[x, y]).unwrap();
        match how {
            "tombstone" => hold_row(&s, "tombstones", x),
            "quarantine" => hold_row(&s, "quarantine", x),
            "floor" => s.add_cs_hashes(&[x], 1, T).unwrap(),
            _ => {
                let l = list(&mut s, true);
                updated(&mut s, l, &[x]);
            }
        }
        assert_eq!(s.held_among(&[y, free]).unwrap(), [true, false], "{how}");
        assert_eq!(s.held_partners().unwrap(), [y], "{how}");
    }
}

/// Confirming a hash takes the copy of its hold its partner was given,
/// sealed name and all; the floor entry holds both.
#[test]
fn a_confirmation_takes_the_partners_copy() {
    let mut s = store();
    let (raw, x, y) = hybrid("confirmed");
    s.conn
        .execute(
            "INSERT INTO quarantine (hash, rule, sealed, at, expires_at)
             VALUES (?1, 'CS-4a', x'0102', 7, 77)",
            [&x[..]],
        )
        .unwrap();
    assert!(matches!(fetched(&mut s, &raw, 0, 0), Inserted::Held));
    assert_eq!(count(&s, "SELECT count(*) FROM quarantine"), 2);
    s.confirm_cs_hash(&x, 1, T).unwrap();
    assert_eq!(count(&s, "SELECT count(*) FROM quarantine"), 0);
    assert_eq!(
        s.held_among(&[y]).unwrap(),
        [true],
        "held through the floor"
    );
}

/// A release doesn't call a hash free while the floor holds its partner.
#[test]
fn a_release_keeps_a_hash_whose_partner_the_floor_holds() {
    let mut s = store();
    let (x, y) = ([0x64u8; 20], [0x65u8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    hold_row(&s, "quarantine", x);
    s.add_cs_hashes(&[y], 1, T).unwrap();
    let free = s
        .release_rows(&[crate::HoldRow {
            hash: x,
            rule: "P-1".into(),
            at: 1,
            sealed: None,
        }])
        .unwrap();
    assert!(free.is_empty());
}

/// A worker's floor report skips a hash with anything stored, unverified
/// or a candidate under a hash paired with it, as under the hash.
#[test]
fn a_workers_report_skips_a_hash_whose_partner_has_rows() {
    for what in ["stored", "unverified", "candidate"] {
        let mut s = store();
        unstored_tables(&s);
        let (x, y) = ([0x66u8; 20], [0x67u8; 20]);
        pairs::record(&s.conn, &[x, y]).unwrap();
        match what {
            "stored" => {
                stored(&s, [0xee; 20], Some(y));
            }
            _ => {
                keyed_by(&s, y);
                if what == "unverified" {
                    s.conn.execute("DELETE FROM import_candidates", []).unwrap();
                } else {
                    s.conn.execute("DELETE FROM unverified_items", []).unwrap();
                }
            }
        }
        let before = count(&s, "SELECT count(*) FROM torrents")
            + count(&s, "SELECT count(*) FROM unverified_items")
            + count(&s, "SELECT count(*) FROM import_candidates");
        let (added, skipped) = s.tombstone_from_worker_unless_stored(&[x], 7, 10).unwrap();
        assert_eq!((added, skipped), (0, vec![x]), "{what}");
        let after = count(&s, "SELECT count(*) FROM torrents")
            + count(&s, "SELECT count(*) FROM unverified_items")
            + count(&s, "SELECT count(*) FROM import_candidates");
        assert_eq!(after, before, "{what}: nothing taken");
    }
}

/// The start-up sweep (each side it walks) and `held_partners` on stores
/// of 1M and 10M torrents, half of them hybrids with their pairs, and
/// 10,000 tombstones. Run with `cargo test --release -p lodestar-store
/// --lib pair_costs -- --ignored --nocapture`.
#[test]
#[ignore = "measurement; writes stores of several GB"]
fn pair_costs_on_1m_and_10m_stores() {
    for n in [1_000_000i64, 10_000_000] {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("lodestar.db");
        let mut s = Store::open(&path, crate::StoreConfig::default()).unwrap();
        s.conn
            .execute_batch(&format!(
                "BEGIN;
                 WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n})
                 INSERT INTO torrents (id, info_hash, info_hash_v2, name, size, piece_len,
                     piece_count, file_count, info_size, flags, discovered_at, metadata_at,
                     last_seen_at)
                 SELECT i, randomblob(20), CASE WHEN i % 2 = 0 THEN randomblob(32) END,
                     'x', 1, 1, 1, 1, 1, 0, 0, 0, 0 FROM n;
                 INSERT INTO swarm_pairs (v1, v2)
                     SELECT info_hash, substr(info_hash_v2, 1, 20) FROM torrents
                     WHERE info_hash_v2 IS NOT NULL;
                 INSERT INTO tombstones (hash, rule, at)
                     SELECT randomblob(20), 'P-1', 1 FROM torrents LIMIT 10000;
                 COMMIT;"
            ))
            .unwrap();
        let lists = crate::floor::list_hashes(&s.conn).unwrap();
        for (by_torrent, by_row) in [(false, false), (true, true)] {
            let t = std::time::Instant::now();
            s.sweep_held_stored_by(by_torrent, by_row, &lists).unwrap();
            eprintln!(
                "{n} torrents: sweep by {}: {:?}",
                if by_torrent { "torrent" } else { "held hash" },
                t.elapsed()
            );
        }
        let t = std::time::Instant::now();
        let partners = s.held_partners().unwrap();
        eprintln!(
            "{n} torrents: held_partners ({} found): {:?}",
            partners.len(),
            t.elapsed()
        );
    }
}

/// A floor-marked list's new version of 100k and 1M hashes, on a store
/// with as many pairs: the transaction that applies it. Run with `cargo
/// test --release -p lodestar-store --lib floor_version_costs --
/// --ignored --nocapture`.
#[test]
#[ignore = "measurement"]
fn floor_version_costs_at_100k_and_1m() {
    for n in [100_000u32, 1_000_000] {
        let dir = tempfile::tempdir().unwrap();
        let mut s = Store::open(
            dir.path().join("lodestar.db"),
            crate::StoreConfig::default(),
        )
        .unwrap();
        let h = |i: u32, tag: u8| {
            let mut h = [tag; 20];
            h[..4].copy_from_slice(&i.to_be_bytes());
            h
        };
        {
            let tx = s.conn.unchecked_transaction().unwrap();
            for i in 0..n {
                pairs::record(&tx, &[h(i, 1), h(i, 2)]).unwrap();
            }
            tx.commit().unwrap();
        }
        let l = list(&mut s, true);
        let hashes: Vec<[u8; 20]> = (0..n).map(|i| h(i, 1)).collect();
        let t = std::time::Instant::now();
        updated(&mut s, l, &hashes);
        eprintln!("{n} hashes: floor version applied in {:?}", t.elapsed());
    }
}
