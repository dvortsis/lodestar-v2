//! Taking a confirmation back (§20.5.2, `lodestar_store::size_drops`): its
//! entry goes, with the payload signature no other entry gives and what
//! only that dropped. Every other hold stays.

use lodestar_store::hold_sig::Payload;
use lodestar_store::size_drops::PAYLOAD_EVIDENCE;
use lodestar_store::{Filtered, Held, Store, StoreConfig, WriteBatch};

const A: [u8; 20] = [0xa1; 20];
const B: [u8; 20] = [0xb1; 20];
const SIG: u64 = 0xfedc_ba98_7654_3210;
const OTHER: u64 = 77;

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

fn payload(sig: u64) -> Payload {
    Payload {
        sig,
        files: Some(3),
        bytes: Some(70 << 20),
    }
}

/// CS-8a's evidence for these signatures, as the filter writes it.
fn evidence(sigs: &[u64]) -> Vec<u8> {
    let mut out = Vec::new();
    for s in sigs {
        out.push(PAYLOAD_EVIDENCE);
        out.extend(s.to_le_bytes());
    }
    out
}

fn write(s: &mut Store, hashes: &[[u8; 20]], rule: &str, held: Held, sigs: &[u64], at: i64) {
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes,
            rule,
            action: 4,
            held: Some(held),
            sealed: None,
            evidence: &evidence(sigs),
            at,
            expires_at: 1 << 40,
            adult_hold: false,
        }],
        ..WriteBatch::default()
    })
    .unwrap();
}

/// Holds `hash` for review with a payload, and confirms it.
fn confirm(s: &mut Store, hash: [u8; 20], sig: u64) {
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes: &[hash],
            rule: "CS-2a",
            action: 3,
            held: Some(Held::Quarantine),
            sealed: Some(b"sealed"),
            evidence: &[],
            at: 10,
            expires_at: 1 << 40,
            adult_hold: false,
        }],
        hold_sigs: &[(hash, payload(sig))],
        ..WriteBatch::default()
    })
    .unwrap();
    assert_eq!(s.confirm_cs(&hash, 0, 20).unwrap().sigs, [sig]);
}

fn drop_by_sizes(s: &mut Store, hash: [u8; 20], sigs: &[u64]) {
    write(s, &[hash], "CS-8a", Held::Tombstone, sigs, 30);
}

/// As the API takes entries back: the hashes it frees, in order.
fn take_back(s: &mut Store, hashes: &[[u8; 20]]) -> Vec<[u8; 20]> {
    let back = s.take_back_cs(hashes).unwrap();
    let mut freed = back.freed;
    s.release_unfounded(|hs| freed.extend_from_slice(hs))
        .unwrap();
    freed.sort_unstable();
    freed
}

fn held(s: &Store, hash: [u8; 20]) -> bool {
    s.held_among(&[hash]).unwrap()[0]
}

fn count(s: &Store, sql: &str) -> i64 {
    s.connection().query_row(sql, [], |r| r.get(0)).unwrap()
}

#[test]
fn what_only_its_sizes_dropped_can_come_in_again() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    let (x, y) = ([1; 20], [2; 20]);
    // Both hashes of one torrent, as a drop writes them.
    write(&mut s, &[x, y], "CS-8a", Held::Tombstone, &[SIG], 30);
    assert!(held(&s, x) && held(&s, y));
    assert_eq!(s.take_back_releases(&[A]).unwrap(), 2);

    assert_eq!(take_back(&mut s, &[A]), [x, y]);
    assert!(s.cs_sigs().unwrap().is_empty());
    assert!(!held(&s, x) && !held(&s, y) && !held(&s, A));
    assert_eq!(count(&s, "SELECT count(*) FROM cs_sig_drops"), 0);
}

#[test]
fn another_confirmation_with_the_same_sizes_keeps_them() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, SIG);
    let x = [1; 20];
    drop_by_sizes(&mut s, x, &[SIG]);

    let entries = s.own_cs_entries(None, 10).unwrap();
    assert!(entries.iter().all(|e| e.payloads[0].shared));
    assert_eq!(s.take_back_releases(&[A]).unwrap(), 0);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert!(held(&s, x), "the other entry gives the same sizes");
    assert!(held(&s, A), "which are its own as well");
    assert_eq!(take_back(&mut s, &[B]), [x, A]);
}

#[test]
fn a_second_signature_that_matched_keeps_a_drop() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, OTHER);
    let x = [1; 20];
    drop_by_sizes(&mut s, x, &[SIG, OTHER]);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert!(held(&s, x));
    assert_eq!(take_back(&mut s, &[B]), [x]);
}

#[test]
fn a_hold_by_anything_else_stays() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    // On the entry's own hash: another rule's hold and a worker's block.
    write(&mut s, &[A], "CS-3a", Held::Quarantine, &[], 40);
    s.tombstone_from_worker(&[A], 7, 40).unwrap();
    // Dropped by the sizes, and held by something else as well.
    let (listed, reviewed, entry) = ([1; 20], [2; 20], [3; 20]);
    for h in [listed, reviewed, entry] {
        drop_by_sizes(&mut s, h, &[SIG]);
    }
    write(&mut s, &[listed], "CS-1b", Held::Tombstone, &[], 50);
    write(&mut s, &[reviewed], "CS-3a", Held::Quarantine, &[], 50);
    s.report_cs_hashes(&[entry], 1, 50).unwrap();

    assert!(take_back(&mut s, &[A]).is_empty());
    for h in [A, listed, reviewed, entry] {
        assert!(held(&s, h) || s.filter_state().unwrap().cs_hashes.iter().any(|c| c.0 == h));
    }
    let rule = |h: [u8; 20], table: &str| -> Option<String> {
        s.connection()
            .query_row(
                &format!("SELECT max(rule) FROM {table} WHERE hash = ?1"),
                [&h[..]],
                |r| r.get(0),
            )
            .unwrap()
    };
    assert_eq!(rule(A, "quarantine").as_deref(), Some("CS-3a"));
    assert_eq!(rule(A, "tombstones").as_deref(), Some("worker-floor:7"));
    assert_eq!(rule(listed, "tombstones").as_deref(), Some("CS-1b"));
    assert_eq!(rule(reviewed, "quarantine").as_deref(), Some("CS-3a"));
    assert_eq!(
        rule(reviewed, "tombstones"),
        None,
        "only the review holds it"
    );
    // The entry's drop goes when the entry is taken back in its turn.
    assert_eq!(rule(entry, "tombstones").as_deref(), Some("CS-8a"));
    assert_eq!(take_back(&mut s, &[entry]), [entry]);
}

#[test]
fn only_a_row_its_own_entry_caused_goes_with_it() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    write(&mut s, &[A], "CS-1a", Held::Tombstone, &[], 40);
    assert_eq!(take_back(&mut s, &[A]), [A]);
    // Not an entry: nothing on it is touched.
    write(&mut s, &[B], "CS-1a", Held::Tombstone, &[], 40);
    assert!(take_back(&mut s, &[B]).is_empty());
    assert!(held(&s, B));
}

#[test]
fn a_drop_without_a_recorded_cause_goes_with_the_last_signature() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, OTHER);
    let old = [1; 20];
    write(&mut s, &[old], "CS-8a", Held::Tombstone, &[], 5);
    // The preview counts it only for what leaves no signature.
    assert_eq!(s.take_back_releases(&[A]).unwrap(), 0);
    assert_eq!(s.take_back_releases(&[A, B]).unwrap(), 1);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert!(
        held(&s, old),
        "a signature is left that may have dropped it"
    );
    assert_eq!(take_back(&mut s, &[B]), [old]);
}

fn origins(s: &Store) -> Vec<([u8; 20], u8)> {
    let mut v = s.filter_state().unwrap().cs_hashes;
    v.sort_unstable();
    v
}

/// Whichever came first, the import's entry is there after the undo: from
/// a file, or an import that's tied to none.
#[test]
fn an_entry_an_import_gives_too_stays_as_the_imports() {
    for (file, import_first) in [(true, true), (true, false), (false, true), (false, false)] {
        let way = format!("file {file}, import first {import_first}");
        let mut s = mem();
        let import = |s: &mut Store| {
            if file {
                s.sync_floor_file("a.txt", &[A], 5).map(|_| ())
            } else {
                s.add_cs_hashes(&[A], 2, 5)
            }
            .unwrap()
        };
        if import_first {
            import(&mut s);
        }
        confirm(&mut s, A, SIG);
        if !import_first {
            import(&mut s);
        }
        assert_eq!(origins(&s), [(A, 0)], "{way}");
        write(&mut s, &[A], "CS-1a", Held::Tombstone, &[], 40);
        drop_by_sizes(&mut s, [1; 20], &[SIG]);

        let back = s.take_back_cs(&[A]).unwrap();
        assert_eq!((back.own, back.kept), (vec![A], vec![A]), "{way}");
        assert_eq!((back.sigs, back.freed), (vec![SIG], vec![]), "{way}");
        assert_eq!(origins(&s), [(A, 2)], "{way}");
        assert!(s.own_cs_entries(None, 10).unwrap().is_empty(), "{way}");
        // The import never blocked by sizes: only the hash stays refused.
        assert_eq!(s.release_unfounded(|_| {}).unwrap(), 1, "{way}");
        assert!(held(&s, A), "{way}");
        // It isn't yours any more, so there's nothing to take back.
        assert!(s.take_back_cs(&[A]).unwrap().own.is_empty(), "{way}");
        assert_eq!(origins(&s), [(A, 2)], "{way}");
    }
}

/// An own drop and an adult hold's row on one hash, in either order: the
/// adult hold is there after the undo.
#[test]
fn an_adult_holds_row_outlasts_a_confirmation() {
    let adult = |s: &mut Store, x: [u8; 20], held: Held, expires_at: i64| {
        s.write(&WriteBatch {
            filtered: &[Filtered {
                hashes: &[x],
                rule: "CS-3a",
                action: 3,
                held: Some(held),
                sealed: None,
                evidence: &[],
                at: 25,
                expires_at,
                adult_hold: true,
            }],
            ..WriteBatch::default()
        })
        .unwrap();
    };
    let x = [1; 20];
    for expiring in [false, true] {
        let mut s = mem();
        confirm(&mut s, A, SIG);
        if expiring {
            adult(&mut s, x, Held::Quarantine, 50);
        } else {
            adult(&mut s, x, Held::Tombstone, 50);
        }
        drop_by_sizes(&mut s, x, &[SIG]);
        s.purge_filter(60, 0).unwrap();
        assert!(take_back(&mut s, &[A]).is_empty(), "{expiring}");
        let row = s.tombstone_row(&x).unwrap().expect("still held");
        assert_eq!((row.rule.as_str(), row.adult_hold), ("CS-3a", true));
    }
}

/// Holds `x` by an adult hold of `rule`, tombstoned or expiring into it.
fn adult_hold(s: &mut Store, x: [u8; 20], rule: &str, held: Held) {
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes: &[x],
            rule,
            action: 3,
            held: Some(held),
            sealed: None,
            evidence: &[],
            at: 25,
            expires_at: 50,
            adult_hold: true,
        }],
        ..WriteBatch::default()
    })
    .unwrap();
}

fn row(s: &Store, h: [u8; 20]) -> Option<(String, bool)> {
    let t = s.tombstone_row(&h).unwrap()?;
    Some((t.rule, t.adult_hold))
}

/// An adult hold's row over a drop by sizes ends, in each way it can: while
/// the signature is on the floor the drop stands again, and nothing calls
/// the hash free.
#[test]
fn a_drop_by_sizes_stands_again_when_the_adult_row_over_it_ends() {
    for order in ["adult first", "drop first", "expiring"] {
        for how in ["rule", "rule hashes", "release", "many"] {
            let what = format!("{order}, {how}");
            let mut s = mem();
            confirm(&mut s, A, SIG);
            let x = [1; 20];
            if order == "drop first" {
                drop_by_sizes(&mut s, x, &[SIG]);
            }
            let held_as = if order == "expiring" {
                Held::Quarantine
            } else {
                Held::Tombstone
            };
            adult_hold(&mut s, x, "CS-3a", held_as);
            if order != "drop first" {
                drop_by_sizes(&mut s, x, &[SIG]);
            }
            s.purge_filter(60, 0).unwrap();
            assert_eq!(row(&s, x), Some(("CS-3a".into(), true)), "{what}");

            let mut freed = Vec::new();
            match how {
                "rule" => {
                    s.release_rules(&["CS-3a".into()], |hs| freed.extend_from_slice(hs))
                        .unwrap();
                }
                "rule hashes" => {
                    s.release_rule_hashes("CS-3a", &[x], |hs| freed.extend_from_slice(hs))
                        .unwrap();
                }
                "release" => assert!(s.release(&x).unwrap()),
                _ => assert_eq!(s.release_many(&[x]).unwrap(), [true]),
            }
            assert!(freed.is_empty(), "{what}");
            assert_eq!(row(&s, x), Some(("CS-8a".into(), false)), "{what}");
            // And it goes with its signature, as any other.
            assert_eq!(take_back(&mut s, &[A]), [x], "{what}");
        }
    }
}

/// An adult hold's row over a hybrid's drop by sizes ends, in each way a
/// release can end it: both hashes stay refused, and the store still knows
/// that they're one torrent's, also when only one was dropped.
#[test]
fn both_hashes_of_a_drop_by_sizes_stay_refused_after_an_adult_hold() {
    let (x, y) = ([1; 20], [2; 20]);
    for dropped in [&[x, y][..], &[x], &[y]] {
        for way in ["release", "release_many", "release_rules"] {
            let mut s = mem();
            confirm(&mut s, A, SIG);
            s.connection()
                .execute(
                    "INSERT INTO swarm_pair_keys (k, sealed)
                     VALUES (pair_k(?1), pair_open(?1, ?2)), (pair_k(?2), pair_open(?2, ?1))",
                    [&x[..], &y[..]],
                )
                .unwrap();
            write(&mut s, dropped, "CS-8a", Held::Tombstone, &[SIG], 30);
            for h in dropped {
                adult_hold(&mut s, *h, "P-1", Held::Tombstone);
                assert_eq!(row(&s, *h), Some(("P-1".into(), true)));
            }
            match way {
                // One's release lifts the other's copy too.
                "release" => assert!(s.release(&dropped[0]).unwrap()),
                "release_many" => {
                    s.release_many(dropped).unwrap();
                }
                _ => {
                    s.release_rules(&["P-1".into()], |hs| assert_eq!(hs, &[] as &[[u8; 20]]))
                        .unwrap();
                }
            }
            let what = format!("{way}, {} dropped", dropped.len());
            for h in dropped {
                assert_eq!(row(&s, *h), Some(("CS-8a".into(), false)), "{what}");
            }
            assert!(held(&s, x) && held(&s, y), "{what}");
            assert_eq!(s.swarm_partners(&[x]).unwrap(), [y], "{what}");
        }
    }
}

/// A drop that records no cause couldn't stand again, so no adult hold's
/// row takes its place.
#[test]
fn an_adult_row_never_replaces_a_drop_without_a_recorded_cause() {
    for held_as in [Held::Tombstone, Held::Quarantine] {
        for adult_first in [false, true] {
            let mut s = mem();
            confirm(&mut s, A, SIG);
            let x = [1; 20];
            if adult_first {
                adult_hold(&mut s, x, "CS-3a", held_as);
            }
            drop_by_sizes(&mut s, x, &[]);
            if !adult_first {
                adult_hold(&mut s, x, "CS-3a", held_as);
            }
            s.purge_filter(60, 0).unwrap();
            assert_eq!(row(&s, x), Some(("CS-8a".into(), false)));
            s.release_rules(&["CS-3a".into()], |_| {}).unwrap();
            assert!(held(&s, x));
        }
    }
}

/// Taken back, a hash whose sizes something else on the floor blocks is
/// held for them at once: a drop's from before it was confirmed, or its
/// own, given by another entry or by none.
#[test]
fn a_hash_whose_sizes_stay_blocked_is_held_when_its_entry_goes() {
    // Another signature dropped it, and confirming took that row.
    let mut s = mem();
    confirm(&mut s, B, OTHER);
    drop_by_sizes(&mut s, A, &[OTHER]);
    confirm(&mut s, A, SIG);
    assert_eq!(row(&s, A), None);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert_eq!(row(&s, A), Some(("CS-8a".into(), false)));
    assert_eq!(take_back(&mut s, &[B]), [A]);

    // Two confirmed with the same sizes.
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, SIG);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert_eq!(row(&s, A), Some(("CS-8a".into(), false)));
    assert_eq!(take_back(&mut s, &[B]), [A]);

    // The signature is on the floor without an entry.
    let mut s = mem();
    s.add_cs_sig(SIG, 1).unwrap();
    confirm(&mut s, A, SIG);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert_eq!(row(&s, A), Some(("CS-8a".into(), false)));
    // Once that's gone, the next look releases it.
    assert!(s.remove_cs_sig(SIG).unwrap());
    assert_eq!(s.release_unfounded(|_| {}).unwrap(), 1);
}

/// A worker's floor report on a hash stands for the rest of its time once
/// what took its place is taken back, however that came about; it goes when
/// its time is up or its worker is revoked, as any report.
#[test]
fn a_workers_report_stands_again_for_the_rest_of_its_time() {
    let report = |s: &mut Store, h| {
        s.tombstone_from_worker(&[h], 7, 15).unwrap();
    };
    let x = [1; 20];
    let ways = [
        "dropped",
        "own row",
        "late",
        "confirmed after",
        "adult between",
    ];
    for way in ways {
        for end in ["expiry", "revoke"] {
            for early in [false, true] {
                let what = format!("{way}, {end}, early {early}");
                let mut s = mem();
                confirm(&mut s, A, SIG);
                let mut mine = vec![A];
                match way {
                    "dropped" => {
                        report(&mut s, x);
                        drop_by_sizes(&mut s, x, &[SIG]);
                    }
                    "own row" => {
                        s.report_cs_hashes(&[x], 1, 20).unwrap();
                        mine.push(x);
                        report(&mut s, x);
                        write(&mut s, &[x], "CS-1a", Held::Tombstone, &[], 40);
                    }
                    "late" => {
                        drop_by_sizes(&mut s, x, &[SIG]);
                        report(&mut s, x);
                    }
                    "confirmed after" => {
                        report(&mut s, x);
                        drop_by_sizes(&mut s, x, &[SIG]);
                        confirm(&mut s, x, SIG);
                        mine.push(x);
                    }
                    _ => {
                        report(&mut s, x);
                        drop_by_sizes(&mut s, x, &[SIG]);
                        adult_hold(&mut s, x, "CS-3a", Held::Tombstone);
                    }
                }
                let lapse = |s: &mut Store| match end {
                    "expiry" => {
                        assert!(s.expire_worker_floor(15).unwrap().is_empty());
                        s.expire_worker_floor(16).unwrap().len()
                    }
                    _ => {
                        assert!(s.purge_worker_floor(8).unwrap().is_empty());
                        s.purge_worker_floor(7).unwrap().len()
                    }
                };
                if early {
                    assert_eq!(lapse(&mut s), 0, "{what}: it isn't the row that holds");
                }
                let mut freed = take_back(&mut s, &mine);
                if way == "adult between" {
                    assert_eq!(row(&s, x), Some(("CS-3a".into(), true)), "{what}");
                    s.release_rules(&["CS-3a".into()], |hs| freed.extend_from_slice(hs))
                        .unwrap();
                }
                if !early {
                    assert!(!freed.contains(&x), "{what}");
                    let t = s.tombstone_row(&x).unwrap().expect("reported");
                    assert_eq!((t.rule.as_str(), t.at), ("worker-floor:7", 15), "{what}");
                    assert_eq!(lapse(&mut s), 1, "{what}");
                }
                assert!(!held(&s, x), "{what}");
                assert_eq!(count(&s, "SELECT count(*) FROM cs_drop_reports"), 0);
            }
        }
    }
}

/// The drop by sizes that takes an entry's row says nothing of what was
/// read: the mark that row had was of a decision by the hash.
#[test]
fn a_drop_that_takes_an_entrys_row_has_no_listing_mark() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, SIG);
    write(&mut s, &[A], "CS-1a", Held::Tombstone, &[], 30);
    assert_eq!(s.tombstone_row(&A).unwrap().unwrap().listed, Some(false));
    assert!(take_back(&mut s, &[A]).is_empty());
    let t = s.tombstone_row(&A).unwrap().unwrap();
    assert_eq!((t.rule.as_str(), t.listed), ("CS-8a", None));
}

/// No release removes a worker's report: under a drop by sizes, or a row of
/// your own entry, it stands again however that row was released.
#[test]
fn a_release_leaves_the_workers_report_under_a_row() {
    let x = [1; 20];
    for rule in ["CS-8a", "CS-1a"] {
        for how in ["rule", "rule hashes", "release", "many"] {
            for reported in [true, false] {
                let what = format!("{rule}, {how}, {reported}");
                let mut s = mem();
                if rule == "CS-8a" {
                    confirm(&mut s, A, SIG);
                }
                if reported {
                    s.tombstone_from_worker(&[x], 7, 15).unwrap();
                }
                write(&mut s, &[x], rule, Held::Tombstone, &[SIG], 30);
                let mut freed = Vec::new();
                match how {
                    "rule" => {
                        s.release_rules(&[rule.into()], |hs| freed.extend_from_slice(hs))
                            .unwrap();
                    }
                    "rule hashes" => {
                        s.release_rule_hashes(rule, &[x], |hs| freed.extend_from_slice(hs))
                            .unwrap();
                    }
                    "release" => assert!(s.release(&x).unwrap()),
                    // The batch keeps what the floor's sizes still block.
                    _ => {
                        assert_eq!(s.release_many(&[x]).unwrap(), [true]);
                        if rule == "CS-8a" {
                            assert_eq!(row(&s, x), Some(("CS-8a".into(), false)), "{what}");
                            freed = take_back(&mut s, &[A]);
                        }
                    }
                }
                let left = s.tombstone_row(&x).unwrap().map(|t| (t.rule, t.at));
                let report = reported.then(|| ("worker-floor:7".to_owned(), 15));
                assert_eq!(left, report, "{what}");
                assert!(!(reported && freed.contains(&x)), "{what}");
                assert_eq!(count(&s, "SELECT count(*) FROM cs_drop_reports"), 0);
            }
        }
    }
}

/// An import's entry that is settled out of the floor leaves behind what
/// else holds its hash: a payload signature that dropped it, or a worker's
/// report, though confirming it took their row.
#[test]
fn a_settled_removal_leaves_what_else_holds_the_hash() {
    use lodestar_store::FloorSource;
    let x = [1; 20];
    for (by_sizes, reported) in [(true, false), (false, true), (true, true), (false, false)] {
        let what = format!("{by_sizes}, {reported}");
        let mut s = mem();
        confirm(&mut s, A, SIG);
        if reported {
            s.tombstone_from_worker(&[x], 7, 15).unwrap();
        }
        // Without a cause, what dropped it has gone since.
        let dropped = if by_sizes { SIG } else { 5 };
        drop_by_sizes(&mut s, x, &[dropped]);
        s.sync_floor_file("f.txt", &[x], 31).unwrap();
        confirm(&mut s, x, OTHER);
        assert_eq!(row(&s, x), None, "{what}");
        let back = s.take_back_cs(&[x]).unwrap();
        assert_eq!(back.kept, [x], "{what}");
        s.release_unfounded(|_| {}).unwrap();
        assert_eq!(s.sync_floor_file("f.txt", &[], 32).unwrap(), 1);
        let src = FloorSource::File("f.txt".into());
        let done = s.resolve_pending_floor(&src, None, true, 33).unwrap();
        assert_eq!(done.unblocked, [x], "{what}");
        let expected = match (by_sizes, reported) {
            (true, _) => Some("CS-8a"),
            (_, true) => Some("worker-floor:7"),
            _ => None,
        };
        // Before and after what the entry held is released, as the API does.
        for _ in 0..2 {
            let left = row(&s, x).map(|(rule, _)| rule);
            assert_eq!(left.as_deref(), expected, "{what}");
            s.release_many(&done.unblocked).unwrap();
        }
        assert_eq!(held(&s, x), expected.is_some(), "{what}");
    }
}

/// Of two workers' reports beside a drop, the later one is kept, whichever
/// came first.
#[test]
fn the_later_of_two_reports_beside_a_drop_is_kept() {
    let x = [1; 20];
    for (first, second) in [((7, 15), (8, 25)), ((8, 25), (7, 15))] {
        let mut s = mem();
        confirm(&mut s, A, SIG);
        drop_by_sizes(&mut s, x, &[SIG]);
        for (worker, at) in [first, second] {
            s.tombstone_from_worker(&[x], worker, at).unwrap();
        }
        assert!(take_back(&mut s, &[A]).is_empty());
        let t = s.tombstone_row(&x).unwrap().expect("reported");
        assert_eq!((t.rule.as_str(), t.at), ("worker-floor:8", 25));
    }
}

/// A revoke lets go of a worker's rows and of its reports beside other rows
/// together, or of neither.
#[test]
fn a_revoke_takes_both_kinds_of_reports_or_neither() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    let (x, y) = ([1; 20], [2; 20]);
    s.tombstone_from_worker(&[x, y], 7, 15).unwrap();
    drop_by_sizes(&mut s, x, &[SIG]);
    let both = "SELECT (SELECT count(*) FROM cs_drop_reports)
                    + (SELECT count(*) FROM tombstones WHERE rule = 'worker-floor:7')";
    s.connection()
        .execute_batch(
            "CREATE TEMP TRIGGER stop BEFORE DELETE ON main.tombstones
             BEGIN SELECT RAISE(ABORT, 'stop'); END",
        )
        .unwrap();
    assert!(s.purge_worker_floor(7).is_err());
    assert_eq!(count(&s, both), 2);
    s.connection().execute_batch("DROP TRIGGER stop").unwrap();
    assert_eq!(s.purge_worker_floor(7).unwrap(), [y]);
    assert_eq!(count(&s, both), 0);
}

/// With no signature left, a drop that says nothing is released whenever
/// it's looked for: after a stop between the two steps, or when its own
/// entry outlasted the last signature.
#[test]
fn drops_without_a_cause_go_whenever_no_signature_is_left() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    let (old, entry) = ([1; 20], [2; 20]);
    for h in [old, entry] {
        drop_by_sizes(&mut s, h, &[]);
    }
    s.report_cs_hashes(&[entry], 1, 50).unwrap();
    // Stopped after the entry went: the next start looks again.
    s.take_back_cs(&[A]).unwrap();
    assert_eq!(s.release_unfounded(|_| {}).unwrap(), 1);
    assert!(!held(&s, old));
    assert!(held(&s, entry), "its own entry holds it");
    assert_eq!(take_back(&mut s, &[entry]), [entry]);
}

/// The list counts a signature's drops once, however many entries share it.
#[test]
fn entries_that_share_a_signature_are_listed_quickly() {
    let mut s = mem();
    let entries: Vec<[u8; 20]> = (1..=200u8).map(|n| [n; 20]).collect();
    for h in &entries {
        confirm(&mut s, *h, SIG);
    }
    many_drops(&s, 100_000);
    let started = std::time::Instant::now();
    let listed = s.own_cs_entries(None, 200).unwrap();
    println!("200 entries, one signature: {:?}", started.elapsed());
    assert_eq!(listed.len(), 200);
    assert!(
        listed
            .iter()
            .all(|e| e.payloads[0].dropped == 100_000 && e.payloads[0].shared)
    );
}

/// `n` drops by [`SIG`].
fn many_drops(s: &Store, n: usize) {
    s.connection()
        .execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < {n})
             INSERT INTO cs_sig_drops (hash, sig)
                 SELECT unhex(printf('%040x', i)), {} FROM n;
             INSERT INTO tombstones (hash, rule, at) SELECT hash, 'CS-8a', 1 FROM cs_sig_drops;",
            SIG as i64
        ))
        .unwrap();
}

/// Its own row goes only when no signature refuses it for another entry.
#[test]
fn a_hash_another_entrys_sizes_refuse_stays_when_its_own_entry_goes() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, OTHER);
    drop_by_sizes(&mut s, A, &[OTHER]);
    write(&mut s, &[A], "CS-1a", Held::Tombstone, &[], 40);
    assert!(take_back(&mut s, &[A]).is_empty());
    assert_eq!(s.tombstone_row(&A).unwrap().unwrap().rule, "CS-8a");
    assert_eq!(take_back(&mut s, &[B]), [A]);
}

#[test]
fn a_drop_committed_after_the_undo_goes_at_the_next_start() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    confirm(&mut s, B, OTHER);
    take_back(&mut s, &[A]);
    // A batch judged before it, and an old drop that says nothing.
    let (late, old) = ([1; 20], [2; 20]);
    drop_by_sizes(&mut s, late, &[SIG]);
    write(&mut s, &[old], "CS-8a", Held::Tombstone, &[], 5);
    let mut freed = Vec::new();
    assert_eq!(
        s.release_unfounded(|hs| freed.extend_from_slice(hs))
            .unwrap(),
        1
    );
    assert_eq!(freed, [late]);
    assert!(held(&s, old));
    // Confirmed again: what it drops from then on stays.
    confirm(&mut s, A, SIG);
    drop_by_sizes(&mut s, late, &[SIG]);
    assert_eq!(s.release_unfounded(|_| {}).unwrap(), 0);
    assert!(held(&s, late));
}

#[test]
fn your_entries_are_listed_with_what_they_block_and_no_imported_ones() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    s.report_cs_hashes(&[B], 1, 25).unwrap();
    s.report_cs_hashes(&[[9; 20]], 2, 99).unwrap();
    drop_by_sizes(&mut s, [1; 20], &[SIG]);
    let e = s.own_cs_entries(None, 10).unwrap();
    assert_eq!(e.len(), 2);
    assert_eq!((e[0].hashes[0], e[0].reported), (B, true));
    assert!(e[0].payloads.is_empty());
    assert_eq!((e[1].hashes[0], e[1].reported), (A, false));
    assert_eq!(e[1].payloads[0].payload, payload(SIG));
    assert_eq!(
        (e[1].payloads[0].dropped, e[1].payloads[0].shared),
        (1, false)
    );
    // Pages.
    let first = s.own_cs_entries(None, 1).unwrap();
    let next = s
        .own_cs_entries(Some((first[0].added_at, first[0].hashes[0])), 10)
        .unwrap();
    assert_eq!([first, next].concat(), e);
}

/// The start's check reads only the links, and is quick with many.
#[test]
fn the_starts_check_is_bounded() {
    let mut s = mem();
    confirm(&mut s, A, SIG);
    let plan: String = s
        .connection()
        .prepare(
            "EXPLAIN QUERY PLAN
             SELECT DISTINCT sig FROM cs_sig_drops EXCEPT SELECT sig FROM cs_sigs",
        )
        .unwrap()
        .query_map([], |r| r.get::<_, String>(3))
        .unwrap()
        .map(Result::unwrap)
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        plan.contains("cs_sig_drops_sig") && !plan.contains("tombstones"),
        "{plan}"
    );
    many_drops(&s, 100_000);
    let started = std::time::Instant::now();
    assert_eq!(s.release_unfounded(|_| {}).unwrap(), 0);
    println!("100,000 links, nothing to release: {:?}", started.elapsed());
    let started = std::time::Instant::now();
    let mut pages = 0;
    let back = s.take_back_cs(&[A]).unwrap();
    assert_eq!(back.sigs, [SIG]);
    assert_eq!(s.release_unfounded(|_| pages += 1).unwrap(), 100_000);
    println!("released in {pages} transactions: {:?}", started.elapsed());
}
