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

/// Pairs recorded: two keyed rows each.
fn pair_count(s: &Store) -> i64 {
    count(s, "SELECT count(*) FROM swarm_pair_keys") / 2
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

/// A hold copied to a torrent's other hash keeps where its text came from.
#[test]
fn a_copied_hold_keeps_its_listing_mark() {
    let s = store();
    for (n, table) in [(1u8, "tombstones"), (2, "quarantine")] {
        for (m, listed) in [(0u8, None), (1, Some(false)), (2, Some(true))] {
            let (held, other) = ([n << 4 | m; 20], [0x80 | n << 4 | m; 20]);
            hold_row(&s, table, held);
            s.conn
                .execute(
                    &format!("UPDATE {table} SET listed = ?2 WHERE hash = ?1"),
                    params![&held[..], listed],
                )
                .unwrap();
            assert_eq!(
                crate::floor::hold_pair(&s.conn, &[held, other]).unwrap(),
                [other]
            );
            let got = match table {
                "tombstones" => s.tombstone_row(&other).unwrap().unwrap().listed,
                _ => s.quarantine_row(&other).unwrap().unwrap().listed,
            };
            assert_eq!(got, listed, "{table}");
        }
    }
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

/// Two paired hashes, a row under each, and the signatures that dropped
/// each; only signature 1 is on the floor.
fn dropped_pair(rows: [(&str, i64); 2], sigs: [Option<i64>; 2]) -> Store {
    let s = store();
    pairs::record(&s.conn, &[[0x47; 20], [0x48; 20]]).unwrap();
    s.conn
        .execute("INSERT INTO cs_sigs (sig, added_at) VALUES (1, 0)", [])
        .unwrap();
    for ((h, (rule, at)), sig) in [[0x47u8; 20], [0x48; 20]].iter().zip(rows).zip(sigs) {
        s.conn
            .execute(
                "INSERT INTO tombstones (hash, rule, at) VALUES (?1, ?2, ?3)",
                params![&h[..], rule, at],
            )
            .unwrap();
        if let Some(sig) = sig {
            s.conn
                .execute(
                    "INSERT INTO cs_sig_drops (hash, sig) VALUES (?1, ?2)",
                    params![&h[..], sig],
                )
                .unwrap();
        }
    }
    s
}

/// A drop by sizes whose signature is gone goes with the copy its partner
/// was given, and with nothing else: not a partner's drop of its own, nor
/// another rule's hold or its copy. While either's signature is on the
/// floor, both stand.
#[test]
fn a_drop_by_sizes_and_its_partners_go_and_stand_together() {
    let (x, y) = ([0x47u8; 20], [0x48u8; 20]);
    let (a, b) = (("CS-8a", 5), ("CS-3a+adult", 5));
    for (rows, sigs, free) in [
        ([a, a], [Some(2), None], vec![x, y]),
        ([a, a], [Some(2), Some(2)], vec![x, y]),
        ([a, ("CS-8a", 6)], [Some(2), Some(2)], vec![x, y]),
        // Another rule's row, and its copy.
        ([b, b], [Some(2), None], vec![]),
        ([b, b], [Some(2), Some(2)], vec![]),
        // The partner's own hold, by another rule or at another time.
        ([a, ("P-2", 5)], [Some(2), None], vec![]),
        ([a, ("CS-8a", 6)], [Some(2), None], vec![]),
        // A signature on the floor dropped one of them.
        ([a, a], [Some(2), Some(1)], vec![]),
        ([a, a], [Some(1), Some(2)], vec![]),
        ([a, ("CS-8a", 6)], [Some(2), Some(1)], vec![]),
    ] {
        let what = format!("{rows:?} {sigs:?}");
        let mut s = dropped_pair(rows, sigs);
        let mut got = Vec::new();
        s.release_unfounded(|hs| got.extend_from_slice(hs)).unwrap();
        got.sort_unstable();
        assert_eq!(got, free, "{what}");
        let left = count(&s, "SELECT count(*) FROM tombstones");
        let stand = sigs.contains(&Some(1)) || rows == [b, b];
        let want = if stand { 2 } else { i64::from(free.is_empty()) };
        assert_eq!(left, want, "{what}");
        assert_eq!(
            count(&s, "SELECT count(*) FROM cs_sig_drops WHERE sig = 2"),
            0
        );
        if sigs.contains(&Some(1)) {
            // They go together once that one leaves too.
            s.conn.execute("DELETE FROM cs_sigs", []).unwrap();
            s.release_unfounded(|hs| got.extend_from_slice(hs)).unwrap();
            got.sort_unstable();
            assert_eq!(got, [x, y], "{what}");
        }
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

/// A pair's rows are keyed values only, and a delete through
/// `delete_torrents` (Report) reaches the partner's row too.
#[test]
fn a_report_deletes_under_the_partner_too() {
    let mut s = store();
    let (x, y) = ([0x4bu8; 20], [0x4cu8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    let id = stored(&s, [0xee; 20], Some(y));
    assert_eq!(s.delete_torrents(&[x]).unwrap(), [id]);
    let cols: Vec<String> = s
        .conn
        .prepare("SELECT name FROM pragma_table_info('swarm_pair_keys') ORDER BY cid")
        .unwrap()
        .query_map(params![], |r| r.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap();
    assert_eq!(cols, ["k", "sealed"]);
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

/// X-rejudge-parallel: the partners a stored torrent's judgment reads
/// ([`Store::swarm_partners`], now a `UNION ALL` lookup) come back each
/// once, whichever way round a pair is stored and if it's stored both
/// ways; its own hashes are never among them.
#[test]
fn swarm_partners_are_each_named_once_whichever_way_round() {
    let s = store();
    let (a, b, c, d) = ([1; 20], [2; 20], [3; 20], [4; 20]);
    let add = |v1: &[u8; 20], v2: &[u8; 20]| {
        pairs::record(s.connection(), &[*v1, *v2]).unwrap();
    };
    // a–b both ways round, c–a reversed, a–d once.
    add(&a, &b);
    add(&b, &a);
    add(&c, &a);
    add(&a, &d);
    let mut got = s.swarm_partners(&[a]).unwrap();
    got.sort();
    assert_eq!(got, [b, c, d]);
    // Its own hashes are left out, a partner of both named once.
    let mut got = s.swarm_partners(&[a, b]).unwrap();
    got.sort();
    assert_eq!(got, [c, d]);
    assert_eq!(
        s.swarm_partners(&[[9; 20]]).unwrap(),
        Vec::<[u8; 20]>::new()
    );
}

// ---------------------------------------------------------------------
// The keyed format (`swarm_pair_keys`, `crate::pair_key`, X-pair-keys).

use crate::StoreConfig;
use crate::pair_key::PairKey;

/// Whether `needle` appears anywhere in `hay`.
fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// The bytes of a store file and its side file, as stored.
fn file_bytes(db: &std::path::Path) -> Vec<u8> {
    let mut out = std::fs::read(db).unwrap();
    let wal = db.with_file_name(format!("{}-wal", db.file_name().unwrap().to_string_lossy()));
    if let Ok(w) = std::fs::read(wal) {
        out.extend(w);
    }
    out
}

fn keyed_config(seal: u8) -> StoreConfig {
    StoreConfig {
        pair_key: Some(PairKey::from_seal_key(&[seal; 32])),
        ..StoreConfig::default()
    }
}

/// Every way the store opens a connection gives it the pair functions:
/// the writer, a reader beside it, the offline opener both ways, the
/// immutable one, an in-memory store and a schema check's own build.
#[test]
fn every_store_connection_has_the_pair_functions() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let writer = Store::open(&db, StoreConfig::default()).unwrap();
    let has = |c: &rusqlite::Connection, what: &str| {
        let k: Option<Vec<u8>> = c
            .query_row("SELECT pair_k(?1)", [&[5u8; 20][..]], |r| r.get(0))
            .unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(k.map(|k| k.len()), Some(20), "{what}");
    };
    has(writer.connection(), "writer");
    let reader = Store::open_reader(&db, StoreConfig::default()).unwrap();
    has(reader.connection(), "reader");
    let busy = std::time::Duration::from_secs(10);
    for access in [
        crate::open::Access::ReadOnly,
        crate::open::Access::ReadWrite,
    ] {
        let c = crate::open::open_file(&db, access, busy).unwrap();
        has(&c, &format!("open_file {access:?}"));
    }
    drop((writer, reader));
    has(
        &crate::open::open_immutable(&db, busy).unwrap(),
        "immutable",
    );
    has(
        Store::open_in_memory(StoreConfig::default())
            .unwrap()
            .connection(),
        "in memory",
    );
    let mut fresh = rusqlite::Connection::open_in_memory().unwrap();
    crate::schema::migrate_to(&mut fresh, crate::schema::MIGRATIONS).unwrap();
    has(&fresh, "a schema build");
}

/// A pair is stored as lookup values and sealed partners, never as the
/// hashes themselves, and a hash's partner comes back from the hash.
#[test]
fn pair_records_are_stored_keyed() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let (x, y) = ([0x5au8; 20], [0xa5u8; 20]);
    {
        let s = Store::open(&db, keyed_config(1)).unwrap();
        pairs::record(&s.conn, &[x, y]).unwrap();
        assert_eq!(pairs::partners(&s.conn, &x).unwrap(), [y]);
        assert_eq!(pairs::partners(&s.conn, &y).unwrap(), [x]);
        let bytes = file_bytes(&db);
        assert!(
            !contains(&bytes, &x) && !contains(&bytes, &y),
            "before a checkpoint"
        );
    }
    let bytes = file_bytes(&db);
    assert!(
        !contains(&bytes, &x) && !contains(&bytes, &y),
        "after close"
    );
}

/// A V25 store's `swarm_pairs` rows convert to the keyed format on the
/// open that migrates it: each hash's partners come from
/// `swarm_pair_keys`.
#[test]
fn the_migration_converts_to_the_keyed_format() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let (x, y) = ([0x6bu8; 20], [0xb6u8; 20]);
    {
        let mut c = rusqlite::Connection::open(&db).unwrap();
        crate::schema::configure(&c, 0).unwrap();
        crate::schema::migrate_to(&mut c, &crate::schema::MIGRATIONS[..25]).unwrap();
        c.execute(
            "INSERT INTO swarm_pairs (v1, v2) VALUES (?1, ?2)",
            params![&x[..], &y[..]],
        )
        .unwrap();
        assert!(contains(&file_bytes(&db), &x), "the plain row is stored");
    }
    let s = Store::open(&db, keyed_config(2)).unwrap();
    assert_eq!(pairs::partners(&s.conn, &x).unwrap(), [y]);
    assert_eq!(pairs::partners(&s.conn, &y).unwrap(), [x]);
    let bytes = file_bytes(&db);
    assert!(
        !contains(&bytes, &x) && !contains(&bytes, &y),
        "after the migration"
    );
    drop(s);
    let bytes = file_bytes(&db);
    assert!(
        !contains(&bytes, &x) && !contains(&bytes, &y),
        "after close"
    );
}

/// A store's pair records answer only to the key that wrote them: a
/// writable open under another key is refused, a reader under it can't
/// look a pair up, and a reset drops the records for the new key.
#[test]
fn a_pair_lookup_needs_the_install_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let (x, y) = ([0x71u8; 20], [0x72u8; 20]);
    {
        let s = Store::open(&db, keyed_config(3)).unwrap();
        pairs::record(&s.conn, &[x, y]).unwrap();
    }
    let err = Store::open(&db, keyed_config(4)).unwrap_err().to_string();
    assert!(err.contains("seal.key"), "{err}");
    assert!(!err.contains("PairKey"), "{err}");
    let reader = Store::open_reader(&db, keyed_config(4)).unwrap();
    assert!(
        reader.swarm_partners(&[x]).is_err(),
        "a reader under another key"
    );
    drop(reader);
    // The reset, for a lost key: the records go, the new key is recorded.
    let c = crate::open::open_to_replace(&db, std::time::Duration::ZERO).unwrap();
    assert_eq!(
        crate::pair_key::reset(&c, &PairKey::from_seal_key(&[4; 32])).unwrap(),
        2
    );
    drop(c);
    let s = Store::open(&db, keyed_config(4)).unwrap();
    assert!(pairs::partners(&s.conn, &x).unwrap().is_empty());
    // And the first key is the wrong one.
    drop(s);
    assert!(Store::open(&db, keyed_config(3)).is_err());
}

/// Every open that takes no schema check gets the key check too: under
/// another key, its pair functions refuse every call, so no query reads
/// the store's pairs as empty.
#[test]
fn every_unchecked_open_holds_to_the_key() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    let (x, y) = ([0x73u8; 20], [0x74u8; 20]);
    {
        // Another key than the one a connection here resolves to.
        let s = Store::open(&db, keyed_config(6)).unwrap();
        pairs::record(&s.conn, &[x, y]).unwrap();
    }
    let busy = std::time::Duration::ZERO;
    let refuses = |c: &rusqlite::Connection, what: &str| {
        assert!(
            c.query_row("SELECT pair_k(?1)", [&x[..]], |_| Ok(()))
                .is_err(),
            "{what}"
        );
    };
    refuses(
        &crate::open::open_to_replace(&db, busy).unwrap(),
        "replacing",
    );
    refuses(&crate::open::open_beside(&db, busy).unwrap(), "beside");
    // A newer schema's file opens inert, and is held to the key as well.
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        c.execute(
            "INSERT INTO schema_migrations (version, applied_at) VALUES (?1, 0)",
            [crate::schema::latest_schema_version() + 1],
        )
        .unwrap();
    }
    for access in [
        crate::open::Access::ReadOnly,
        crate::open::Access::ReadWrite,
    ] {
        refuses(
            &crate::open::open_file(&db, access, busy).unwrap(),
            &format!("newer, {access:?}"),
        );
    }
    refuses(
        &crate::open::open_immutable(&db, busy).unwrap(),
        "newer, immutable",
    );
}

mod oracle {
    use std::collections::{BTreeMap, BTreeSet};

    use proptest::prelude::*;

    use super::*;

    fn h(n: u8) -> [u8; 20] {
        [n; 20]
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(48))]

        /// The keyed lookup gives exactly a plain model's partners for any
        /// set of pairs, and a hold under any hash covers its partners as
        /// the model says (`held_with_partners`).
        #[test]
        fn keyed_lookups_match_a_plain_model(
            pairs in proptest::collection::vec((1u8..12, 1u8..12), 0..14),
            held in proptest::collection::btree_set(1u8..12, 0..4),
        ) {
            let s = store();
            let mut model: BTreeMap<u8, BTreeSet<u8>> = BTreeMap::new();
            for &(a, b) in &pairs {
                pairs::record(&s.conn, &[h(a), h(b)]).unwrap();
                if a != b {
                    model.entry(a).or_default().insert(b);
                    model.entry(b).or_default().insert(a);
                }
            }
            for n in &held {
                hold_row(&s, "tombstones", h(*n));
            }
            for n in 1u8..12 {
                let mut got: Vec<u8> = pairs::partners(&s.conn, &h(n))
                    .unwrap()
                    .into_iter()
                    .map(|p| p[0])
                    .collect();
                got.sort_unstable();
                let want: Vec<u8> = model.get(&n).map(|m| m.iter().copied().collect()).unwrap_or_default();
                prop_assert_eq!(&got, &want, "partners of {}", n);
                let covered = held.contains(&n)
                    || model.get(&n).is_some_and(|m| m.iter().any(|p| held.contains(p)));
                prop_assert_eq!(s.held_with_partners(&[h(n)]).unwrap(), covered, "hold reach of {}", n);
            }
        }
    }
}

/// Records with no check row can't be told from another key's: a
/// writable open is refused, and the reset mends it.
#[test]
fn records_without_a_check_are_held_as_another_keys() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("lodestar.db");
    {
        let s = Store::open(&db, keyed_config(5)).unwrap();
        pairs::record(&s.conn, &[[0x81; 20], [0x82; 20]]).unwrap();
        s.conn
            .execute(
                "DELETE FROM settings WHERE key = ?1",
                [crate::pair_key::CHECK_SETTING],
            )
            .unwrap();
    }
    assert!(Store::open(&db, keyed_config(5)).is_err());
    let c = crate::open::open_to_replace(&db, std::time::Duration::ZERO).unwrap();
    crate::pair_key::reset(&c, &PairKey::from_seal_key(&[5; 32])).unwrap();
    drop(c);
    drop(Store::open(&db, keyed_config(5)).unwrap());
}

/// The hold check's partner lookup, timed as X-rejudge-parallel timed it
/// (several readers at once, each with its own connection): the
/// `swarm_pairs` query and the keyed lookup, on the same pairs and disk. Run by hand:
/// `cargo test -p lodestar-store --release pair_lookup_cost -- --ignored --nocapture`.
#[test]
#[ignore = "a measurement, not a check"]
fn pair_lookup_cost() {
    use std::time::Instant;
    const PAIRS: u32 = 100_000;
    const LOOKUPS: u32 = 200_000;
    let h = |i: u32, side: u8| -> [u8; 20] {
        let mut b = [side; 20];
        b[..4].copy_from_slice(&i.to_le_bytes());
        b
    };
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("cost.db");
    let key = PairKey::from_seal_key(&[7; 32]);
    {
        let c = rusqlite::Connection::open(&db).unwrap();
        crate::pair_key::register(&c, Some(key.clone())).unwrap();
        c.execute_batch(
            "PRAGMA journal_mode = WAL;
             CREATE TABLE swarm_pairs (v1 BLOB NOT NULL, v2 BLOB NOT NULL,
                 PRIMARY KEY (v1, v2)) STRICT, WITHOUT ROWID;
             CREATE INDEX swarm_pairs_v2 ON swarm_pairs (v2);
             CREATE TABLE swarm_pair_keys (k BLOB NOT NULL, sealed BLOB NOT NULL,
                 PRIMARY KEY (k, sealed)) STRICT, WITHOUT ROWID;
             BEGIN;",
        )
        .unwrap();
        for i in 0..PAIRS {
            let (a, b) = (h(i, 1), h(i, 2));
            c.execute(
                "INSERT INTO swarm_pairs VALUES (?1, ?2)",
                params![&a[..], &b[..]],
            )
            .unwrap();
            c.execute(
                "INSERT INTO swarm_pair_keys VALUES (pair_k(?1), pair_open(?1, ?2)),
                                                    (pair_k(?2), pair_open(?2, ?1))",
                params![&a[..], &b[..]],
            )
            .unwrap();
        }
        c.execute_batch("COMMIT; PRAGMA wal_checkpoint(TRUNCATE);")
            .unwrap();
    }
    let old = "SELECT v2 FROM swarm_pairs WHERE v1 = ?1
               UNION ALL SELECT v1 FROM swarm_pairs WHERE v2 = ?1";
    let new = "SELECT pair_open(?1, sealed) FROM swarm_pair_keys WHERE k = pair_k(?1)";
    for readers in [1u32, 4] {
        for (name, sql) in [("V24 plain", old), ("V26 keyed", new)] {
            let start = Instant::now();
            std::thread::scope(|s| {
                for r in 0..readers {
                    let (db, key) = (db.clone(), key.clone());
                    s.spawn(move || {
                        let c = rusqlite::Connection::open(&db).unwrap();
                        crate::pair_key::register(&c, Some(key)).unwrap();
                        let mut stmt = c.prepare_cached(sql).unwrap();
                        let mut found = 0u32;
                        for i in 0..LOOKUPS / readers {
                            // Half the hashes are paired, half aren't.
                            let n = (i * 7919 + r * 104_729) % (2 * PAIRS);
                            let q = if n < PAIRS { h(n, 1) } else { h(n, 3) };
                            found += stmt
                                .query_map([&q[..]], |r| r.get::<_, Vec<u8>>(0))
                                .unwrap()
                                .count() as u32;
                        }
                        assert!(found > 0);
                    });
                }
            });
            let per = start.elapsed().as_secs_f64() * 1e6 / f64::from(LOOKUPS);
            println!("{readers} reader(s), {name}: {per:.2} µs a lookup (wall, all readers)");
        }
    }
}

/// A write that records a hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Holds {
    Batch,
    Claims,
    RefileItem,
    RefileClaims,
    Enrichments,
    Rejudged,
    RefileCandidate,
    ImportTorrent,
    ImportCandidate,
    /// A candidate that claims a second hash, over a row stored under that.
    ImportClaimed,
}

impl Holds {
    const ALL: [Holds; 10] = [
        Holds::Batch,
        Holds::Claims,
        Holds::RefileItem,
        Holds::RefileClaims,
        Holds::Enrichments,
        Holds::Rejudged,
        Holds::RefileCandidate,
        Holds::ImportTorrent,
        Holds::ImportCandidate,
        Holds::ImportClaimed,
    ];

    /// Holds `h`. Returns the torrents it says it deleted, when it does.
    fn hold(self, s: &mut Store, h: [u8; 20], held: crate::Held) -> Option<Vec<i64>> {
        self.hold_by(s, h, held, "U-1", false)
    }

    /// [`Holds::hold`] by `rule`, over a core hold for an import record
    /// with `core_beneath`.
    fn hold_by(
        self,
        s: &mut Store,
        h: [u8; 20],
        held: crate::Held,
        rule: &str,
        core_beneath: bool,
    ) -> Option<Vec<i64>> {
        use crate::unverified::{RefiledClaims, RefiledUnverified};
        let hashes = [h];
        let f = crate::Filtered {
            hashes: &hashes,
            rule,
            action: 2,
            held: Some(held),
            sealed: None,
            evidence: &[],
            at: 1,
            expires_at: 99,
            adult_hold: false,
        };
        // Those that judge a stored torrent again have one under `h`.
        let own = |s: &Store| stored(s, h, None);
        let src = SourceId::new(0).unwrap();
        let generation = s.class_gen().unwrap();
        match self {
            Holds::Batch => Some(
                s.write(&WriteBatch {
                    filtered: &[f],
                    ..WriteBatch::default()
                })
                .unwrap()
                .deleted,
            ),
            Holds::Claims => Some(s.hold_claims(&[f]).unwrap()),
            Holds::RefileItem => {
                let id = keyed_by(s, h);
                let r = RefiledUnverified {
                    id,
                    filtered: Some(f),
                };
                let done = s.refile_unverified(&[r], || true).unwrap().unwrap();
                Some(done.torrents_deleted)
            }
            Holds::RefileClaims => {
                let id = own(s);
                let claims = crate::claims::Claims {
                    name: Some("x".into()),
                    ..Default::default()
                };
                assert!(s.put_claims(id, src, &claims, false).unwrap());
                let r = RefiledClaims {
                    torrent_id: id,
                    source: src,
                    filtered: Some(f),
                };
                let done = s.refile_claims(&[r], || true).unwrap().unwrap();
                Some(done.torrents_deleted)
            }
            Holds::Enrichments | Holds::Rejudged => {
                let id = own(s);
                let r = crate::Refiled {
                    id,
                    filtered: f,
                    flags: 0,
                };
                if self == Holds::Enrichments {
                    s.set_enrichments_at(generation, &[], &[r]).unwrap();
                } else {
                    s.set_rejudged_at(generation, 0, &[r], &[id]).unwrap();
                }
                assert!(!is_stored(s, id));
                None
            }
            Holds::RefileCandidate => {
                keyed_by(s, h);
                s.conn
                    .execute("UPDATE import_jobs SET candidates = 1", [])
                    .unwrap();
                let id = s.waiting_candidates(0, 10).unwrap()[0].id;
                let r = crate::import::RefiledCandidate {
                    id,
                    core_beneath,
                    filtered: f,
                };
                s.refile_import_candidates(&[r], 1, || true).unwrap();
                None
            }
            Holds::ImportTorrent | Holds::ImportCandidate | Holds::ImportClaimed => {
                self.import(s, h, f, None, core_beneath);
                None
            }
        }
    }

    /// Commits an import record the filter holds with `f`, by a hash rule
    /// that matched `matched`, or over a core hold.
    fn import(
        self,
        s: &mut Store,
        h: [u8; 20],
        f: crate::Filtered<'_>,
        matched: Option<[u8; 20]>,
        core_beneath: bool,
    ) {
        use crate::import::{
            Completeness, Decision, ImportBatch, ImportCandidate, ImportRecord, ImportTorrent,
            Privacy, Verification,
        };
        let source = s.register_source("magnetico", "1", T).unwrap();
        let job = reading(s);
        let hits = [f];
        let decision = Decision {
            hits: &hits,
            marks: 0,
            matched,
            core_beneath,
        };
        let (raw, _) = plain("imported");
        let mut info = lodestar_metainfo::Info::parse(&raw).unwrap();
        info.v1 = Some(lodestar_metainfo::InfoHash(h));
        let torrent = s.preparer().prepare(&info, None).unwrap();
        // The other hash it claims, and the partial row stored under it.
        let claimed = [0x61u8; 32];
        let over = (self == Holds::ImportClaimed).then(|| {
            let mut v1 = [0u8; 20];
            v1.copy_from_slice(&claimed[..20]);
            let id = stored(s, v1, None);
            s.conn
                .execute(
                    "UPDATE torrents SET flags = ?2 WHERE id = ?1",
                    [id, flags::FILES_PARTIAL],
                )
                .unwrap();
            id
        });
        let record = if self == Holds::ImportTorrent {
            ImportRecord::Torrent(ImportTorrent {
                torrent: &torrent,
                completeness: Completeness::Partial,
                verification: Verification::Unknown,
                privacy: Privacy::Unknown,
                repair: 0,
                source_at: None,
                files_dropped: 0,
                decision,
            })
        } else {
            ImportRecord::Candidate(ImportCandidate {
                hash: lodestar_metainfo::InfoHash(h),
                hash_v2: over.map(|_| lodestar_metainfo::InfoHashV2(claimed)),
                name: Some(b"imported"),
                size: Some(9),
                privacy: Privacy::Unknown,
                source_at: None,
                decision,
            })
        };
        s.commit_import_batch(&ImportBatch {
            job,
            seq: 1,
            position: b"1",
            source,
            source_bytes: 1,
            at: T,
            class_gen: None,
            lists_epoch: None,
            records: &[record],
        })
        .unwrap();
        assert!(over.is_none_or(|id| !is_stored(s, id)));
    }
}

/// Every write that records a hold deletes, with it, what's stored under
/// the held hash's partner, whichever of the two it is: the row is gone,
/// logged for the indexer and among the ids returned.
///
/// `Store::tombstone_from_worker` is the exception: a remote worker's
/// report never removes a row, which this node judges itself.
#[test]
fn a_hold_leaves_nothing_stored_under_it() {
    let mut left = Vec::new();
    for write in Holds::ALL {
        for held in [crate::Held::Tombstone, crate::Held::Quarantine] {
            for side in 0..2 {
                let mut s = store();
                unstored_tables(&s);
                let (x, y) = ([0x41u8; 20], [0x42u8; 20]);
                pairs::record(&s.conn, &[x, y]).unwrap();
                let (h, other) = if side == 0 { (x, y) } else { (y, x) };
                let ids = [stored(&s, [0xee; 20], Some(other)), stored(&s, other, None)];
                imported(&s, &ids);
                let free = stored(&s, [0xef; 20], None);
                let deleted = write.hold(&mut s, h, held);
                let what = format!("{write:?} {held:?} {side}");
                assert!(held_under(&s, h), "{what}");
                assert!(is_stored(&s, free), "{what}");
                let logged = reindexed(&s);
                let done = |id: &i64| {
                    !is_stored(&s, *id)
                        && logged.contains(id)
                        && deleted.as_ref().is_none_or(|d| d.contains(id))
                };
                if !ids.iter().all(done) {
                    left.push(what);
                }
            }
        }
    }
    assert!(left.is_empty(), "{left:#?}");
}

/// An import job that's reading.
fn reading(s: &mut Store) -> i64 {
    use crate::import::{NewImportJob, Phase};
    let job = s
        .create_import_job(&NewImportJob {
            adapter: "magnetico",
            adapter_ver: 1,
            dataset: b"ds",
            schema_sig: b"sig",
            options: b"",
            credential: None,
            at: T,
        })
        .unwrap();
    s.set_import_phase(job.id, job.revision, Phase::Reading, T)
        .unwrap();
    job.id
}

/// Marks stored torrents as partial imports.
fn imported(s: &Store, ids: &[i64]) {
    for id in ids {
        s.conn
            .execute(
                "UPDATE torrents SET flags = ?2 WHERE id = ?1",
                [*id, flags::IMPORTED | flags::FILES_PARTIAL],
            )
            .unwrap();
    }
}

/// Your rules and the packs never delete, on a
/// record's word alone, a torrent you corrected or one with verified
/// details: it's a filter hit only. The child-safety core's hold stands,
/// also over the hash paired with the record's, except over a torrent with
/// verified details an import finds under the record's own hash. A record
/// with files was judged with your correction of that one already.
#[test]
fn a_records_hold_and_the_torrents_it_reaches() {
    /// Where the torrent is, or where each of two is.
    #[derive(Debug, Clone, Copy, PartialEq)]
    enum Rows {
        Own,
        Partner,
        /// A partial import under the record's hash, the torrent under
        /// its partner.
        Both,
    }
    for write in [
        Holds::ImportCandidate,
        Holds::RefileCandidate,
        Holds::ImportTorrent,
    ] {
        for rows in [Rows::Own, Rows::Partner, Rows::Both] {
            for held in [crate::Held::Tombstone, crate::Held::Quarantine] {
                for (rule, beneath) in [
                    ("U-1", false),
                    ("U-1", true),
                    ("CS-4a", false),
                    ("CS-1a", false),
                    ("L-1", false),
                ] {
                    for (corrected, verified) in
                        [(false, false), (true, false), (false, true), (true, true)]
                    {
                        let mut s = store();
                        unstored_tables(&s);
                        let (x, y) = ([0x41u8; 20], [0x42u8; 20]);
                        pairs::record(&s.conn, &[x, y]).unwrap();
                        let id = stored(&s, if rows == Rows::Own { x } else { y }, None);
                        let mut ids = vec![id];
                        if !verified {
                            imported(&s, &ids);
                        }
                        if rows == Rows::Both {
                            ids.push(stored(&s, x, None));
                            imported(&s, &ids[1..]);
                        }
                        if corrected {
                            let c = crate::ClassCorrection {
                                adult: None,
                                not_junk: true,
                            };
                            assert!(s.set_correction(id, c).unwrap());
                        }
                        let found = rows == Rows::Own && write != Holds::RefileCandidate;
                        // One over a core hold stands where the core's does.
                        let kept = match rule {
                            "U-1" if !beneath => {
                                let read = write == Holds::ImportTorrent && rows == Rows::Own;
                                verified || (corrected && !read)
                            }
                            "U-1" | "CS-4a" => verified && found,
                            _ => false,
                        };
                        write.hold_by(&mut s, x, held, rule, beneath);
                        let what = format!(
                            "{write:?} {rows:?} {held:?} {rule} {beneath} {corrected} {verified}"
                        );
                        assert!(ids.iter().all(|id| is_stored(&s, *id) == kept), "{what}");
                        assert_eq!(held_under(&s, x), !kept, "{what}");
                        // Held as the rule says, never harder.
                        let n = |t: &str| count(&s, &format!("SELECT count(*) FROM {t}")) > 0;
                        let quarantined = held == crate::Held::Quarantine;
                        assert_eq!(n("quarantine"), !kept && quarantined, "{what}");
                        assert_eq!(n("tombstones"), !kept && !quarantined, "{what}");
                        assert_eq!(count(&s, "SELECT count(*) FROM filter_hits"), 1, "{what}");
                    }
                }
            }
        }
    }
}

/// A list's match on a hash paired with the record's own stands, over a
/// torrent with verified details too.
#[test]
fn a_lists_match_on_a_paired_hash_stands() {
    let mut s = store();
    let (x, y) = ([0x41u8; 20], [0x42u8; 20]);
    pairs::record(&s.conn, &[x, y]).unwrap();
    let id = stored(&s, y, None);
    let hashes = [x];
    let f = crate::Filtered {
        hashes: &hashes,
        rule: "L-1",
        action: 2,
        held: Some(crate::Held::Tombstone),
        sealed: None,
        evidence: b"",
        at: T,
        expires_at: T + 1,
        adult_hold: false,
    };
    Holds::ImportCandidate.import(&mut s, x, f, Some(y), false);
    assert!(!is_stored(&s, id) && held_under(&s, x));
}

/// A torrent the core's hold on a record took is stored again once it's
/// released and fetched, under either of its hashes.
#[test]
fn a_release_lets_a_torrent_a_records_hold_took_back_in() {
    for write in [
        Holds::ImportCandidate,
        Holds::RefileCandidate,
        Holds::ImportTorrent,
    ] {
        for both in [false, true] {
            for side in 0..2 {
                let mut s = store();
                unstored_tables(&s);
                let (raw, a, b) = hybrid("released");
                let Inserted::New(id) = fetched(&mut s, &raw, 0, 0) else {
                    panic!("stored");
                };
                // Stored under one of its hashes only, and held by the other.
                let (key, h) = if side == 0 { (a, b) } else { (b, a) };
                s.conn
                    .execute(
                        "UPDATE torrents SET info_hash = ?2, info_hash_v2 = NULL WHERE id = ?1",
                        rusqlite::params![id, &key[..]],
                    )
                    .unwrap();
                if both {
                    let other = stored(&s, h, None);
                    imported(&s, &[other]);
                }
                write.hold_by(&mut s, h, crate::Held::Quarantine, "CS-4a", false);
                let what = format!("{write:?} {both} {side}");
                assert!(!is_stored(&s, id), "{what}");
                assert!(
                    matches!(fetched(&mut s, &raw, 0, 0), Inserted::Held),
                    "{what}"
                );
                assert!(s.release(&h).unwrap(), "{what}");
                assert!(!s.held_with_partners(&[a, b]).unwrap(), "{what}");
                assert!(
                    matches!(fetched(&mut s, &raw, 0, 0), Inserted::New(_)),
                    "{what}"
                );
            }
        }
    }
}

/// A record with files under the v2 hash of a torrent you corrected leaves
/// it: only your correction of a row with the record's own key was read.
#[test]
fn a_hold_under_a_v2_hash_leaves_a_corrected_torrent() {
    for (corrected, kept) in [(true, true), (false, false)] {
        let mut s = store();
        unstored_tables(&s);
        let (x, w) = ([0x41u8; 20], [0x42u8; 20]);
        let id = stored(&s, w, Some(x));
        imported(&s, &[id]);
        if corrected {
            let c = crate::ClassCorrection {
                adult: None,
                not_junk: true,
            };
            assert!(s.set_correction(id, c).unwrap());
        }
        Holds::ImportTorrent.hold(&mut s, x, crate::Held::Tombstone);
        assert_eq!(is_stored(&s, id), kept, "{corrected}");
        assert_eq!(held_under(&s, x), !kept, "{corrected}");
    }
}
