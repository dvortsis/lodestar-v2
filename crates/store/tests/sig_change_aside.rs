//! A change that adds payload signatures (CS-8a keys) takes effect on
//! what's stored at the change: the matches the search found, and every
//! torrent stored after what it could see, are put aside to be judged at
//! once; when the search didn't cover the change, the core gate is set.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::hold_sig::specific_sig;
use lodestar_store::reindex_prune::ReindexReaders;
use lodestar_store::{
    CORE_GATE_KEY, Filtered, Held, MAX_ASIDE, NewTorrent, PreparedTorrent, SigAside, SourceId,
    Store, StoreConfig, WriteBatch, flags,
};

const DHT: SourceId = SourceId::new(0).unwrap();
/// Two sizes over 64 KiB and not multiples of it: a specific payload.
const SPECIFIC: [i64; 2] = [70_001, 90_003];
const OTHER: [i64; 2] = [80_011, 100_013];
const T: i64 = 1_000;

fn d(entries: Vec<(&str, OwnedValue)>) -> OwnedValue {
    OwnedValue::Dict(
        entries
            .into_iter()
            .map(|(k, v)| (k.as_bytes().to_vec(), v))
            .collect(),
    )
}

/// A synthetic multi-file info dict with files of these sizes.
fn info_dict(name: &str, sizes: &[i64]) -> Vec<u8> {
    let files = sizes
        .iter()
        .enumerate()
        .map(|(n, &len)| {
            d(vec![
                ("length", OwnedValue::Int(len)),
                (
                    "path",
                    OwnedValue::List(vec![OwnedValue::Bytes(format!("part{n}.bin").into_bytes())]),
                ),
            ])
        })
        .collect();
    let total: i64 = sizes.iter().sum();
    let pieces = (total + 16_383) / 16_384;
    to_vec(&d(vec![
        ("files", OwnedValue::List(files)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", OwnedValue::Bytes(vec![0; pieces as usize * 20])),
    ]))
}

fn sig_of(sizes: &[i64]) -> Option<u64> {
    specific_sig(sizes.iter().map(|&s| s as u64).collect())
}

/// Stores a synthetic torrent: its id and swarm hash.
fn stored(s: &mut Store, name: &str, sizes: &[i64]) -> (i64, [u8; 20]) {
    let raw = info_dict(name, sizes);
    let info = Info::parse(&raw).unwrap();
    let hash = info.swarm_hashes().next().unwrap().0;
    let id = s
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: DHT,
        }])
        .unwrap()[0]
        .id();
    (id, hash)
}

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

/// Whether stored torrent `id` is put aside to be judged.
fn aside(s: &Store, id: i64) -> bool {
    s.connection()
        .query_row("SELECT flags FROM torrents WHERE id = ?1", [id], |r| {
            r.get::<_, i64>(0)
        })
        .unwrap()
        & flags::LIST_PENDING
        != 0
}

fn gated(s: &Store) -> bool {
    s.connection()
        .query_row(
            "SELECT EXISTS (SELECT 1 FROM settings WHERE key = ?1)",
            [CORE_GATE_KEY],
            |r| r.get(0),
        )
        .unwrap()
}

/// A torrent reported, a repost of its payload under another name and
/// hash, and an unrelated torrent: the original's hash, the repost's id,
/// the unrelated one's id.
fn library(s: &mut Store) -> ([u8; 20], i64, i64) {
    let (_, original) = stored(s, "Original", &SPECIFIC);
    let (repost, _) = stored(s, "Renamed Repost", &SPECIFIC);
    let (unrelated, _) = stored(s, "Unrelated", &OTHER);
    (original, repost, unrelated)
}

#[test]
fn a_signature_change_puts_its_matches_aside() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let sig = sig_of(&SPECIFIC).unwrap();
    assert_eq!(s.cs_sigs_for(&[original]).unwrap(), [sig]);
    // Stored after what the search could see.
    let (late, _) = stored(&mut s, "Late", &OTHER);
    let found = SigAside {
        sigs: vec![sig],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    let floored = s
        .report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert_eq!(floored.sigs, [sig]);
    assert!(aside(&s, repost), "the match");
    assert!(aside(&s, late), "stored after the search");
    assert!(!aside(&s, unrelated));
    assert!(!gated(&s));
    // The key is held: nothing more to add.
    assert!(s.cs_sigs_for(&[original]).unwrap().is_empty());
}

#[test]
fn a_confirmation_puts_its_signatures_matches_aside() {
    let mut s = mem();
    let (repost, _) = stored(&mut s, "Renamed Repost", &SPECIFIC);
    let (unrelated, _) = stored(&mut s, "Unrelated", &OTHER);
    // A hold kept the signature of a torrent that was never stored.
    let held = [0x51; 20];
    let sig = sig_of(&SPECIFIC).unwrap();
    quarantine(&mut s, held, Some(sig));
    assert_eq!(s.cs_sigs_for(&[held]).unwrap(), [sig]);
    let found = SigAside {
        sigs: vec![sig],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    s.confirm_cs_aside(&held, 0, T, Some(&found)).unwrap();
    assert!(aside(&s, repost));
    assert!(!aside(&s, unrelated));
    assert!(!gated(&s));
}

#[test]
fn a_signature_the_search_did_not_cover_gates_the_core() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let found = SigAside {
        sigs: vec![sig_of(&OTHER).unwrap()],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(gated(&s));
    assert!(!aside(&s, repost), "the gate holds it back");
}

#[test]
fn no_search_or_more_than_the_bound_gates_the_core() {
    // No search: no index, or a read that failed.
    let mut s = mem();
    let (original, _, _) = library(&mut s);
    s.report_cs_hashes_aside(&[original], 0, T, None).unwrap();
    assert!(gated(&s));
    // More than the bound.
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let found = SigAside {
        sigs: vec![sig_of(&SPECIFIC).unwrap()],
        ids: (0..=MAX_ASIDE as i64).collect(),
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(gated(&s));
    assert!(!aside(&s, repost));
    // A key added by itself.
    let mut s = mem();
    s.add_cs_sig(77, T).unwrap();
    assert!(gated(&s));
}

/// The bound is over what the search found and the torrents with a
/// matching claim together: past it, the core is gated and none put aside.
#[test]
fn matching_claims_count_towards_the_bound() {
    for (searched, claimed, over) in [
        (0, MAX_ASIDE, false),
        (0, MAX_ASIDE + 1, true),
        (1, MAX_ASIDE, true),
        (1, MAX_ASIDE - 1, false),
    ] {
        let mut s = mem();
        let mut fill = lodestar_store::claim_sigs::Fill::default();
        while !fill.step(&mut s, 9, std::time::Duration::MAX).unwrap() {}
        let (original, repost, unrelated) = library(&mut s);
        let sig = sig_of(&SPECIFIC).unwrap();
        s.connection()
            .execute(
                "INSERT INTO claim_sigs (sig, torrent_id, source_id)
                 WITH RECURSIVE n (id) AS (SELECT 0 UNION ALL SELECT id + 1 FROM n LIMIT ?3)
                 SELECT ?1, id + ?2, 1 FROM n",
                (sig as i64, repost, claimed as i64),
            )
            .unwrap();
        let found = SigAside {
            sigs: vec![sig],
            // Not among those with a claim.
            ids: (0..searched).map(|i| -1 - i).collect(),
            after: unrelated,
            reindexed: s.reindex_head().unwrap(),
            pin: None,
        };
        s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
            .unwrap();
        assert_eq!(gated(&s), over, "{searched} {claimed}");
        assert_eq!(aside(&s, repost), !over, "{searched} {claimed}");
    }
}

#[test]
fn a_held_signature_changes_nothing() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let sig = sig_of(&SPECIFIC).unwrap();
    let found = SigAside {
        sigs: vec![sig],
        ids: vec![],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(!aside(&s, repost));
    // Reporting the repost adds no key: nothing is put aside, and the core
    // isn't gated, whatever was searched.
    let repost_hash: [u8; 20] = s
        .connection()
        .query_row(
            "SELECT info_hash FROM torrents WHERE id = ?1",
            [repost],
            |r| r.get::<_, Vec<u8>>(0),
        )
        .unwrap()
        .try_into()
        .unwrap();
    assert!(s.cs_sigs_for(&[repost_hash]).unwrap().is_empty());
    s.report_cs_hashes_aside(&[repost_hash], 0, T, None)
        .unwrap();
    assert!(!gated(&s));
    assert!(!aside(&s, unrelated));
}

fn hold<'a>(
    hashes: &'a [[u8; 20]],
    rule: &'static str,
    expires_at: i64,
    adult_hold: bool,
) -> Filtered<'a> {
    Filtered {
        hashes,
        rule,
        action: 3,
        held: Some(Held::Quarantine),
        sealed: Some(b"sealed"),
        evidence: &[],
        at: 10,
        expires_at,
        adult_hold,
    }
}

fn quarantine(s: &mut Store, hash: [u8; 20], sig: Option<u64>) {
    let hashes = [hash];
    let sigs: Vec<([u8; 20], u64)> = sig.map(|v| (hash, v)).into_iter().collect();
    s.write(&WriteBatch {
        filtered: &[hold(&hashes, "CS-2a", 1_000, false)],
        hold_sigs: &sigs,
        ..WriteBatch::default()
    })
    .unwrap();
}

#[test]
fn a_row_changed_since_the_search_is_put_aside_too() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let sig = sig_of(&SPECIFIC).unwrap();
    let found = SigAside {
        sigs: vec![sig],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    // Changed after the search read the index: its entry may not match
    // the row as stored.
    s.connection()
        .execute(
            "INSERT INTO reindex_log (torrent_id) VALUES (?1)",
            [unrelated],
        )
        .unwrap();
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(aside(&s, unrelated));
    assert!(!gated(&s));
}

/// Logs a re-index of `id` and lets the prune take the log, as it does
/// once every index has applied it.
fn logged_and_pruned(s: &Store, id: i64) {
    let c = s.connection();
    c.execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
        .unwrap();
    c.execute("DELETE FROM reindex_log", []).unwrap();
}

#[test]
fn an_entry_pruned_before_the_change_gates_the_core() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let found = SigAside {
        sigs: vec![sig_of(&SPECIFIC).unwrap()],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    logged_and_pruned(&s, unrelated);
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(gated(&s));
}

#[test]
fn the_aside_pin_holds_the_log_against_the_prune() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("t.db");
    let mut s = Store::open(&path, StoreConfig::default()).unwrap();
    let (original, repost, unrelated) = library(&mut s);
    // Held from where the prune has taken the log to, before the search.
    let key = s.pin_aside().unwrap();
    let searched = s.reindex_head().unwrap();
    for id in [repost, unrelated] {
        s.connection()
            .execute("INSERT INTO reindex_log (torrent_id) VALUES (?1)", [id])
            .unwrap();
    }
    let head = s.reindex_head().unwrap();
    // Every index has applied the whole log.
    let readers = ReindexReaders::open(&path).unwrap();
    readers.set("live", head).unwrap();
    readers.prune(10_000).unwrap();
    let left: Vec<i64> = s
        .reindex_after(searched, 100)
        .unwrap()
        .into_iter()
        .map(|(_, id)| id)
        .collect();
    assert_eq!(left, [repost, unrelated], "kept for the change");
    // The change lets its own record go in its own transaction, and puts
    // aside what the log names; the prune then takes the log.
    let found = SigAside {
        sigs: vec![sig_of(&SPECIFIC).unwrap()],
        ids: vec![],
        after: head,
        reindexed: searched,
        pin: Some(key.clone()),
    };
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    assert!(!gated(&s));
    assert!(aside(&s, repost) && aside(&s, unrelated));
    assert_eq!(s.setting_i64(&key).unwrap(), None);
    readers.prune(10_000).unwrap();
    // Only what the put-aside itself logged, past every index, is left.
    let left = s.reindex_after(searched, 100).unwrap();
    assert!(left.iter().all(|(seq, _)| *seq > head), "{left:?}");
}

#[test]
fn each_change_holds_the_log_with_its_own_record() {
    let mut s = mem();
    let (a, b) = (s.pin_aside().unwrap(), s.pin_aside().unwrap());
    assert_ne!(a, b);
    s.unpin_aside(&a).unwrap();
    assert_eq!(s.setting_i64(&a).unwrap(), None);
    assert!(
        s.setting_i64(&b).unwrap().is_some(),
        "the other change's stays"
    );
    // At start, before any change, every record left is let go.
    let c = s.pin_aside().unwrap();
    assert_eq!(s.clear_aside_pins().unwrap(), 2);
    for k in [b, c] {
        assert_eq!(s.setting_i64(&k).unwrap(), None);
    }
}

/// A torrent the writer judged with the engine from before the change, and
/// writes after it: put aside at its write.
#[test]
fn a_write_judged_before_the_change_is_put_aside() {
    let mut s = mem();
    let (original, repost, unrelated) = library(&mut s);
    let judged_at = s.filter_state().unwrap().core_epoch;
    let found = SigAside {
        sigs: vec![sig_of(&SPECIFIC).unwrap()],
        ids: vec![repost],
        after: unrelated,
        reindexed: s.reindex_head().unwrap(),
        pin: None,
    };
    s.report_cs_hashes_aside(&[original], 0, T, Some(&found))
        .unwrap();
    let raw = info_dict("Late Repost", &SPECIFIC);
    let info = Info::parse(&raw).unwrap();
    let p = s.preparer().prepare(&info, Some(&raw)).unwrap();
    s.write(&WriteBatch {
        prepared: &[PreparedTorrent {
            torrent: &p,
            discovered_at: T,
            metadata_at: T,
            extra_flags: 0,
            source: DHT,
            verified: true,
        }],
        core_epoch: Some(judged_at),
        ..WriteBatch::default()
    })
    .unwrap();
    let late = s
        .find(&info.swarm_hashes().next().unwrap())
        .unwrap()
        .unwrap();
    assert!(aside(&s, late));
}
