//! Whether a hold read a source's listing or the torrent's own metadata
//! (`lodestar_store::LISTED`).

use lodestar_store::{Filtered, Held, LISTED, Store, StoreConfig, WriteBatch};

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

fn hold(s: &mut Store, b: u8, rule: &str, held: Held, listed: bool, at: i64, adult_hold: bool) {
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes: &[[b; 20]],
            rule,
            action: 3 | if listed { LISTED } else { 0 },
            held: Some(held),
            sealed: None,
            evidence: &[],
            at,
            expires_at: at + 10,
            adult_hold,
        }],
        ..WriteBatch::default()
    })
    .unwrap();
}

#[test]
fn a_hold_says_where_what_it_read_came_from() {
    let mut s = mem();
    for (b, held) in [(1, Held::Tombstone), (2, Held::Quarantine)] {
        for listed in [false, true] {
            hold(&mut s, b, "CS-3a", held, listed, 5, false);
            let got = match held {
                Held::Tombstone => s.tombstone_row(&[b; 20]).unwrap().unwrap().listed,
                Held::Quarantine => s.quarantine_row(&[b; 20]).unwrap().unwrap().listed,
            };
            assert_eq!(got, Some(listed), "the latest hold's");
        }
    }
    assert_eq!(s.quarantined(5).unwrap()[0].listed, Some(true));
    // The action a hit keeps is the filter's own.
    assert_eq!(s.hit_counts(0).unwrap(), [("CS-3a".to_owned(), 3, 4)]);
    // A hash rule reads no text.
    hold(&mut s, 3, "CS-1b", Held::Tombstone, true, 5, false);
    let row = s.tombstone_row(&[3; 20]).unwrap().unwrap();
    assert_eq!(row.listed, Some(false));
    // But a name sealed with it is the listing's.
    s.write(&WriteBatch {
        filtered: &[Filtered {
            hashes: &[[6; 20]],
            rule: "L-7",
            action: 3 | LISTED,
            held: Some(Held::Quarantine),
            sealed: Some(b"sealed"),
            evidence: &[],
            at: 5,
            expires_at: 15,
            adult_hold: false,
        }],
        ..WriteBatch::default()
    })
    .unwrap();
    let row = s.quarantine_row(&[6; 20]).unwrap().unwrap();
    assert_eq!(row.listed, Some(true));
    // A row that keeps its firmer rule keeps its mark with it.
    hold(&mut s, 4, "CS-1a", Held::Tombstone, false, 5, false);
    hold(&mut s, 4, "CS-3a", Held::Tombstone, true, 6, false);
    let row = s.tombstone_row(&[4; 20]).unwrap().unwrap();
    assert_eq!((row.rule.as_str(), row.listed), ("CS-1a", Some(false)));
}

/// The list has the core's drops alone, newest first, and an adult hold's
/// when its quarantine has ended.
#[test]
fn the_cores_drops_on_a_listing_are_listed() {
    let mut s = mem();
    hold(&mut s, 1, "CS-3a", Held::Tombstone, true, 10, false);
    hold(&mut s, 2, "CS-3a", Held::Tombstone, false, 11, false);
    hold(&mut s, 3, "U-1", Held::Tombstone, true, 12, false);
    hold(&mut s, 4, "CS-5a", Held::Quarantine, true, 13, true);
    hold(&mut s, 5, "CS-8a", Held::Tombstone, true, 14, false);
    s.connection()
        .execute(
            "INSERT INTO tombstones (hash, rule, at) VALUES (zeroblob(20), 'CS-3a', 15)",
            [],
        )
        .unwrap();
    let list = |s: &Store, before, n| -> Vec<u8> {
        let rows = s.listed_drops(before, n).unwrap();
        assert!(rows.iter().all(|t| t.listed == Some(true)));
        rows.iter().map(|t| t.hash[0]).collect()
    };
    assert_eq!(list(&s, None, 10), [5, 1]);
    assert_eq!(s.listed_drop_count().unwrap(), (2, 0));
    s.purge_filter(30, 0).unwrap();
    assert_eq!(list(&s, None, 10), [5, 4, 1]);
    assert_eq!(s.listed_drop_count().unwrap(), (3, 1));
    assert_eq!(list(&s, Some((14, [5; 20])), 1), [4]);
}
