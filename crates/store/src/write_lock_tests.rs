//! Every write transaction takes the write lock when it begins
//! ([`crate::begin_write`]). One that begins without it and reads first
//! fails at once with "database is locked" when another connection is
//! writing: SQLite doesn't wait to turn a read into a write.

use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use rusqlite::Connection;

use crate::filter::{Filtered, Held, write};
use crate::{NewSubscription, Result, Store, StoreConfig};

const RULE: &str = "U-1";

/// Runs `f` on a store that holds one quarantined hash and one list, while
/// another connection holds the write lock. That one gives the lock up the
/// first time `f` waits for it, so an `f` that never waits fails.
fn while_locked<T>(f: impl FnOnce(&mut Store, [u8; 20], i64) -> Result<T>) -> T {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let mut store = Store::open(&path, StoreConfig::default()).unwrap();
    let hash = [7u8; 20];
    let tx = store.conn.transaction().unwrap();
    write(
        &tx,
        &[Filtered {
            hashes: &[hash],
            rule: RULE,
            action: 4,
            held: Some(Held::Quarantine),
            sealed: None,
            evidence: &[],
            at: 10,
            expires_at: 20,
            adult_hold: false,
        }],
    )
    .unwrap();
    tx.commit().unwrap();
    let list = store
        .add_subscription(&NewSubscription {
            url: "https://lists.example/a.txt",
            name: "a",
            kind: 1,
            format: None,
            action: 1,
            floor: false,
            interval_secs: 3600,
        })
        .unwrap();

    let other = Connection::open(&path).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    let waits = Arc::new(AtomicU32::new(0));
    let seen = waits.clone();
    store
        .conn
        .busy_handler(Some(move |_| {
            if seen.fetch_add(1, Ordering::SeqCst) == 0 {
                other.execute_batch("COMMIT").unwrap();
            }
            true
        }))
        .unwrap();
    let done = f(&mut store, hash, list);
    assert!(
        waits.load(Ordering::SeqCst) > 0,
        "it never waited for the lock: {:?}",
        done.as_ref().err()
    );
    done.unwrap()
}

#[test]
fn a_release_waits_for_another_writer() {
    assert!(while_locked(|s, hash, _| s.release(&hash)));
    assert_eq!(while_locked(|s, hash, _| s.release_many(&[hash])), [true]);
    let by_rule = while_locked(|s, _, _| s.release_rules(&[RULE.to_owned()], |_| ()));
    assert_eq!(by_rule, 1);
    let by_both = while_locked(|s, hash, _| s.release_rule_hashes(RULE, &[hash], |_| ()));
    assert_eq!(by_both, 1);
}

#[test]
fn removing_a_list_waits_for_another_writer() {
    assert!(while_locked(|s, _, list| s.remove_subscription(list)));
}

/// The functions that may begin without the write lock. They only read, or
/// write no more than the connection's own temporary tables.
const READERS: [&str; 8] = [
    "cs_sigs_for",
    "held_among",
    "held_any",
    "held_partners",
    "held_with_partners",
    "payload_for",
    "settle_remote",
    "sync_floor_lists",
];

/// A new writer that forgets [`crate::begin_write`] fails here, not once in
/// a while on a busy node.
#[test]
fn only_readers_begin_without_the_write_lock() {
    let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    let mut files = vec![src];
    let (mut found, mut writers) = (Vec::new(), Vec::new());
    while let Some(path) = files.pop() {
        if path.is_dir() {
            files.extend(std::fs::read_dir(&path).unwrap().map(|e| e.unwrap().path()));
            continue;
        }
        let name = path.file_name().unwrap().to_str().unwrap().to_owned();
        if !name.ends_with(".rs") || name.ends_with("tests.rs") {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap();
        let mut function = "";
        for line in text.lines().take_while(|l| !l.starts_with("mod tests {")) {
            if let Some((_, rest)) = line.split_once("fn ") {
                let end = rest.find(|c: char| !c.is_alphanumeric() && c != '_');
                function = &rest[..end.unwrap_or(rest.len())];
            }
            // `transaction()` and `unchecked_transaction()`.
            if line.contains("transaction()") {
                found.push(function.to_owned());
                if !READERS.contains(&function) {
                    writers.push(format!("{name}: {function}"));
                }
            }
        }
    }
    assert!(writers.is_empty(), "use crate::begin_write in {writers:?}");
    found.sort();
    assert_eq!(found, READERS, "the list above is out of date");
}
