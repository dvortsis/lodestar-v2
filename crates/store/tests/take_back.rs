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
    s.release_unfounded(!back.sigs.is_empty(), |hs| freed.extend_from_slice(hs))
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
    assert_eq!(take_back(&mut s, &[B]), [x]);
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
        assert_eq!(s.release_unfounded(true, |_| {}).unwrap(), 1, "{way}");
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
        s.release_unfounded(false, |hs| freed.extend_from_slice(hs))
            .unwrap(),
        1
    );
    assert_eq!(freed, [late]);
    assert!(held(&s, old));
    // Confirmed again: what it drops from then on stays.
    confirm(&mut s, A, SIG);
    drop_by_sizes(&mut s, late, &[SIG]);
    assert_eq!(s.release_unfounded(false, |_| {}).unwrap(), 0);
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
    s.connection()
        .execute_batch(&format!(
            "WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i + 1 FROM n WHERE i < 100000)
             INSERT INTO cs_sig_drops (hash, sig)
                 SELECT unhex(printf('%040x', i)), {} FROM n;
             INSERT INTO tombstones (hash, rule, at) SELECT hash, 'CS-8a', 1 FROM cs_sig_drops;",
            SIG as i64
        ))
        .unwrap();
    let started = std::time::Instant::now();
    assert_eq!(s.release_unfounded(false, |_| {}).unwrap(), 0);
    println!("100,000 links, nothing to release: {:?}", started.elapsed());
    let started = std::time::Instant::now();
    let mut pages = 0;
    let back = s.take_back_cs(&[A]).unwrap();
    assert_eq!(back.sigs, [SIG]);
    assert_eq!(s.release_unfounded(true, |_| pages += 1).unwrap(), 100_000);
    println!("released in {pages} transactions: {:?}", started.elapsed());
}
