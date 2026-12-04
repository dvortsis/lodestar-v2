//! CS-8a's payload signatures (§20.5.1, §20.5.2): a quarantine hold keeps
//! its torrent's signature until its name is purged; reporting or
//! confirming a torrent adds the signature as a CS-8 key from that CS-1
//! entry; removing the entry removes a signature no other entry gives.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_metainfo::Info;
use lodestar_store::hold_sig::specific_sig;
use lodestar_store::{
    Filtered, Held, NewTorrent, Refiled, SourceId, Store, StoreConfig, WriteBatch,
};

const DHT: SourceId = SourceId::new(0).unwrap();
/// Two sizes over 64 KiB and not multiples of it: a specific payload.
const SPECIFIC: [i64; 2] = [70_001, 90_003];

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

fn held_sig(s: &Store, hash: [u8; 20]) -> Option<i64> {
    s.connection()
        .query_row(
            "SELECT sig FROM quarantine WHERE hash = ?1",
            [&hash[..]],
            |r| r.get(0),
        )
        .unwrap()
}

fn cs_sigs(s: &Store) -> Vec<u64> {
    let mut v = s.filter_state().unwrap().cs_sigs;
    v.sort_unstable();
    v
}

fn mem() -> Store {
    Store::open_in_memory(StoreConfig::default()).unwrap()
}

#[test]
fn a_report_adds_the_stored_payloads_signature_and_deletes_it() {
    let mut s = mem();
    s.seed_core_marker(2).unwrap();
    s.finish_core_rejudge(2).unwrap();
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
    let (id, hash) = stored(&mut s, "synthetic.a", &SPECIFIC);
    let want = sig_of(&SPECIFIC).unwrap();

    let f = s.report_cs_hashes(&[hash], 1, 20).unwrap();
    assert_eq!(f.deleted, [id]);
    assert_eq!(f.sigs, [want]);
    assert_eq!(cs_sigs(&s), [want]);
    assert!(s.torrent(id).unwrap().is_none());
    // A new key: every stored torrent is judged again.
    assert!(s.core_rejudge_due(2).unwrap().is_some());
}

#[test]
fn a_payload_that_isnt_specific_adds_no_signature() {
    let mut s = mem();
    s.seed_core_marker(2).unwrap();
    s.finish_core_rejudge(2).unwrap();
    let (id, hash) = stored(&mut s, "synthetic.small", &[1_000, 2_000]);
    let f = s.report_cs_hashes(&[hash], 1, 20).unwrap();
    assert_eq!(f.deleted, [id]);
    assert!(f.sigs.is_empty());
    assert!(cs_sigs(&s).is_empty());
    assert_eq!(s.core_rejudge_due(2).unwrap(), None);
    let held = [[9; 20]];
    s.write(&WriteBatch {
        filtered: &[hold(&held, "CS-2a", 1_000, false)],
        ..WriteBatch::default()
    })
    .unwrap();
    assert_eq!(
        s.confirm_cs(&held[0], 0, 30).unwrap().sigs,
        Vec::<u64>::new()
    );
}

#[test]
fn a_hold_keeps_its_signature_and_a_confirmation_adds_it() {
    let mut s = mem();
    let h = [7; 20];
    quarantine(&mut s, h, Some(42));
    assert_eq!(held_sig(&s, h), Some(42));
    // A later hold that brings none keeps it.
    quarantine(&mut s, h, None);
    assert_eq!(held_sig(&s, h), Some(42));

    let f = s.confirm_cs(&h, 0, 30).unwrap();
    assert_eq!(f.sigs, [42]);
    assert_eq!(cs_sigs(&s), [42]);
    assert!(s.quarantined(10).unwrap().is_empty());
    let mut st = s.filter_state().unwrap();
    st.cs_hashes.sort();
    assert_eq!(st.cs_hashes, [(h, 0)]);
}

#[test]
fn a_stored_torrent_held_keeps_its_signature() {
    let mut s = mem();
    let want = sig_of(&SPECIFIC).unwrap();
    // Held by a later write under its hash.
    let (_, a) = stored(&mut s, "synthetic.b", &SPECIFIC);
    quarantine(&mut s, a, None);
    assert_eq!(held_sig(&s, a), Some(want as i64));
    // Held when it's judged again.
    let sizes = [80_001, 100_005];
    let (id, b) = stored(&mut s, "synthetic.c", &sizes);
    let hashes = [b];
    let generation = s.class_gen().unwrap();
    s.set_enrichments_at(
        generation,
        &[],
        &[Refiled {
            id,
            filtered: hold(&hashes, "CS-4a", 1_000, false),
            flags: 0,
        }],
    )
    .unwrap()
    .unwrap();
    assert!(s.torrent(id).unwrap().is_none());
    assert_eq!(held_sig(&s, b), sig_of(&sizes).map(|v| v as i64));
}

#[test]
fn removing_an_entry_removes_only_signatures_no_other_entry_gives() {
    let mut s = mem();
    let want = sig_of(&SPECIFIC).unwrap();
    // Two entries give the same signature: a report, and a confirmed hold.
    let (_, a) = stored(&mut s, "synthetic.d", &SPECIFIC);
    s.report_cs_hashes(&[a], 1, 20).unwrap();
    let b = [8; 20];
    quarantine(&mut s, b, Some(want));
    s.confirm_cs(&b, 0, 30).unwrap();
    // And one stored with no entry.
    s.add_cs_sig(5, 40).unwrap();
    assert_eq!(cs_sigs(&s), {
        let mut v = vec![5, want];
        v.sort_unstable();
        v
    });

    assert_eq!(s.remove_cs(&[a]).unwrap(), (1, vec![]));
    assert!(cs_sigs(&s).contains(&want));
    assert_eq!(s.remove_cs(&[b]).unwrap(), (1, vec![want]));
    assert_eq!(cs_sigs(&s), [5]);
    // Nothing left to remove.
    assert_eq!(s.remove_cs(&[a, b]).unwrap(), (0, vec![]));
    assert_eq!(cs_sigs(&s), [5]);
}

#[test]
fn the_purge_leaves_no_signature() {
    let mut s = mem();
    let (plain, adult) = ([3; 20], [4; 20]);
    for (h, is_adult) in [(plain, false), (adult, true)] {
        let hashes = [h];
        s.write(&WriteBatch {
            filtered: &[hold(&hashes, "CS-5a", 100, is_adult)],
            hold_sigs: &[(h, 99)],
            ..WriteBatch::default()
        })
        .unwrap();
    }
    s.purge_filter(200, 0).unwrap();
    let left: i64 = s
        .connection()
        .query_row("SELECT count(*) FROM quarantine", [], |r| r.get(0))
        .unwrap();
    assert_eq!(left, 0);
    // The adult hold is now a tombstone, hash and rule only: confirming it
    // adds the hash and no signature.
    assert_eq!(s.tombstones(10).unwrap().len(), 1);
    assert!(s.confirm_cs(&adult, 0, 300).unwrap().sigs.is_empty());
    assert!(cs_sigs(&s).is_empty());
}

#[test]
fn a_stored_torrent_held_by_the_rejudge_keeps_its_signature() {
    let mut s = mem();
    let sizes = [75_001, 95_007];
    let (id, h) = stored(&mut s, "synthetic.e", &sizes);
    let hashes = [h];
    let generation = s.class_gen().unwrap();
    let epoch = s.lists_epoch().unwrap();
    s.set_rejudged_at(
        generation,
        epoch,
        &[Refiled {
            id,
            filtered: hold(&hashes, "CS-2a", 1_000, false),
            flags: 0,
        }],
        &[id],
    )
    .unwrap()
    .unwrap();
    assert!(s.torrent(id).unwrap().is_none());
    assert_eq!(held_sig(&s, h), sig_of(&sizes).map(|v| v as i64));
}

#[test]
fn a_report_of_several_torrents_ties_each_signature_to_its_own_entry() {
    let mut s = mem();
    let other = [80_003, 99_001];
    let (_, a) = stored(&mut s, "synthetic.f", &SPECIFIC);
    let (_, b) = stored(&mut s, "synthetic.g", &other);
    let (sa, sb) = (sig_of(&SPECIFIC).unwrap(), sig_of(&other).unwrap());
    let f = s.report_cs_hashes(&[a, b], 1, 20).unwrap();
    assert_eq!(f.sigs.len(), 2);
    // Removing one entry removes its own payload's signature only.
    assert_eq!(s.remove_cs(&[a]).unwrap(), (1, vec![sa]));
    assert_eq!(cs_sigs(&s), [sb]);
}

#[test]
fn a_claims_hold_over_a_stored_torrent_keeps_its_signature() {
    let mut s = mem();
    let want = sig_of(&SPECIFIC).unwrap();
    let (id, h) = stored(&mut s, "synthetic.h", &SPECIFIC);
    let hashes = [h];
    assert_eq!(
        s.hold_claims(&[hold(&hashes, "CS-3a", 1_000, false)])
            .unwrap(),
        [id]
    );
    assert_eq!(held_sig(&s, h), Some(want as i64));
    // A claims hold with nothing stored under it keeps none.
    let bare = [[0x33; 20]];
    s.hold_claims(&[hold(&bare, "CS-3a", 1_000, false)])
        .unwrap();
    assert_eq!(held_sig(&s, bare[0]), None);
    // One given a verified list's signature keeps it.
    let given = [[0x34; 20]];
    s.hold_claims_with_sigs(&[hold(&given, "CS-3a", 1_000, false)], &[(given[0], 77)])
        .unwrap();
    assert_eq!(held_sig(&s, given[0]), Some(77));
}

#[test]
fn a_refiled_item_held_keeps_the_signature_it_is_given() {
    use lodestar_store::claims::{Claims, Confidence, Provenance};
    use lodestar_store::unverified::{Network, NewUnverified, RefiledUnverified};
    let mut s = mem();
    let source = s.register_source("feed", "1", 1).unwrap();
    let claims = Claims {
        name: Some("Synthetic Claimed Name".into()),
        size: None,
        files: vec![],
        trackers: vec![],
        ids: vec![],
        description: None,
        publisher: None,
        provenance: Provenance {
            external_ref: None,
            published_at: None,
            confidence: Confidence::Medium,
        },
        adult: None,
        details: None,
    };
    let refile = |s: &mut Store, key: [u8; 20], sigs: &[([u8; 20], u64)]| {
        s.put_unverified(&[NewUnverified {
            network: Network::Bt,
            key: &key,
            source,
            private_source: false,
            claims: Some(&claims),
            at: 1,
        }])
        .unwrap();
        let id = s.unverified(Network::Bt, &key).unwrap().unwrap().id;
        let hashes = [key];
        s.refile_unverified_with_sigs(
            &[RefiledUnverified {
                id,
                filtered: Some(hold(&hashes, "CS-2a", 1_000, false)),
            }],
            sigs,
            || true,
        )
        .unwrap()
        .unwrap();
    };
    // Claims only: no verified file list, no signature.
    refile(&mut s, [0x41; 20], &[]);
    assert_eq!(held_sig(&s, [0x41; 20]), None);
    // A promotion's verified list gives one.
    refile(&mut s, [0x42; 20], &[([0x42; 20], 88)]);
    assert_eq!(held_sig(&s, [0x42; 20]), Some(88));
    assert_eq!(s.confirm_cs(&[0x42; 20], 0, 5).unwrap().sigs, [88]);
}
