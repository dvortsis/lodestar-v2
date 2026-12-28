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

#[path = "support/remote.rs"]
mod support;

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
    let sigs: Vec<_> = sig.map(|v| (hash, v.into())).into_iter().collect();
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
    // A write that holds its hash brings no signature of its own: it
    // takes none from the stored row, verified or not.
    let (_, a) = stored(&mut s, "synthetic.b", &SPECIFIC);
    quarantine(&mut s, a, None);
    assert_eq!(held_sig(&s, a), None);
    assert!(s.confirm_cs(&a, 0, 5).unwrap().sigs.is_empty());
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
    let row = s.quarantine_row(&b).unwrap().unwrap();
    assert_eq!(row.listed, Some(false), "its own name");
    // An import's name is a listing's, also one a remote worker completed;
    // what a worker fetched otherwise is the torrent's own.
    use lodestar_store::flags::{IMPORTED, REMOTE_UNVERIFIED};
    for (n, (flags, listed)) in [
        (IMPORTED, true),
        (IMPORTED | REMOTE_UNVERIFIED, true),
        (REMOTE_UNVERIFIED, false),
    ]
    .into_iter()
    .enumerate()
    {
        let (id, h) = stored(&mut s, &format!("synthetic.i{n}"), &sizes);
        s.connection()
            .execute(
                "UPDATE torrents SET flags = flags | ?2, info_size = ?3 WHERE id = ?1",
                rusqlite::params![id, flags, n as i64],
            )
            .unwrap();
        let hashes = [h];
        let refiled = Refiled {
            id,
            filtered: hold(&hashes, "CS-4a", 1_000, false),
            flags: 0,
        };
        s.set_enrichments_at(generation, &[], &[refiled]).unwrap();
        let row = s.quarantine_row(&h).unwrap().unwrap();
        assert_eq!(row.listed, Some(listed), "{flags}");
    }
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
            hold_sigs: &[(h, 99.into())],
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
fn a_hold_claims_earn_keeps_no_signature() {
    use lodestar_store::claims::{Claims, Confidence, Provenance};
    use lodestar_store::unverified::{Network, NewUnverified, RefiledUnverified};
    let mut s = mem();
    // Over a stored, verified torrent: the claims earned the hold, not its
    // own name and files.
    let (id, h) = stored(&mut s, "synthetic.h", &SPECIFIC);
    let hashes = [h];
    assert_eq!(
        s.hold_claims(&[hold(&hashes, "CS-3a", 1_000, false)])
            .unwrap(),
        [id]
    );
    assert_eq!(held_sig(&s, h), None);
    assert!(s.confirm_cs(&h, 0, 5).unwrap().sigs.is_empty());
    // An item's refile.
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
    // An item's refile that also holds a stored, verified torrent's hash.
    let (tid, k) = stored(&mut s, "synthetic.i", &[81_001, 91_003]);
    let key = [0x45; 20];
    s.put_unverified(&[NewUnverified {
        network: Network::Bt,
        key: &key,
        source,
        private_source: false,
        claims: Some(&claims),
        at: 1,
    }])
    .unwrap();
    let item = s.unverified(Network::Bt, &key).unwrap().expect("an item");
    let keys = [key, k];
    let done = s
        .refile_unverified(
            &[RefiledUnverified {
                id: item.id,
                filtered: Some(hold(&keys, "CS-2a", 1_000, false)),
            }],
            || true,
        )
        .unwrap()
        .unwrap();
    assert_eq!(done.torrents_deleted, [tid]);
    assert_eq!(held_sig(&s, key), None);
    assert_eq!(held_sig(&s, k), None);
    assert!(cs_sigs(&s).is_empty());
}

#[test]
fn a_file_list_this_node_didnt_verify_gives_no_signature() {
    let mut s = mem();
    // A remote worker's row, not verified here.
    let (remote, r) = stored(&mut s, "synthetic.j", &SPECIFIC);
    support::mark_remote_unverified(&s, remote);
    // A partial list.
    let raw = info_dict("synthetic.k", &[82_001, 92_003]);
    let info = Info::parse(&raw).unwrap();
    let p = info.swarm_hashes().next().unwrap().0;
    s.insert(&[NewTorrent {
        info: &info,
        raw_info: Some(&raw),
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: lodestar_store::flags::FILES_PARTIAL,
        source: DHT,
    }])
    .unwrap();
    for h in [r, p] {
        let f = s.report_cs_hashes(&[h], 1, 20).unwrap();
        assert_eq!(f.deleted.len(), 1);
        assert!(f.sigs.is_empty());
    }
    // Nor does a hold written over one.
    let (other, q) = stored(&mut s, "synthetic.l", &[83_001, 93_003]);
    support::mark_remote_unverified(&s, other);
    quarantine(&mut s, q, None);
    assert_eq!(held_sig(&s, q), None);
    assert!(cs_sigs(&s).is_empty());
}

#[test]
fn a_signature_no_entry_gives_stays_unowned() {
    let mut s = mem();
    // Held with no entry, as a rollback can leave one.
    s.add_cs_sig(42, 1).unwrap();
    let h = [0x51; 20];
    quarantine(&mut s, h, Some(42));
    assert_eq!(s.confirm_cs(&h, 0, 5).unwrap().sigs, [42]);
    // The new entry doesn't take it over: removing it keeps the signature.
    assert_eq!(s.remove_cs(&[h]).unwrap(), (1, vec![]));
    assert_eq!(cs_sigs(&s), [42]);
}

#[test]
fn an_import_hold_over_a_stored_torrent_keeps_no_signature() {
    use lodestar_metainfo::InfoHash;
    use lodestar_store::import::{
        Decision, ImportBatch, ImportCandidate, ImportRecord, NewImportJob, Phase, Privacy,
    };
    let mut s = mem();
    let (id, h) = stored(&mut s, "synthetic.m", &SPECIFIC);
    let src = s.register_source("importer", "1", 1).unwrap();
    let job = s
        .create_import_job(&NewImportJob {
            adapter: "importer",
            adapter_ver: 1,
            dataset: b"ds",
            schema_sig: b"sig",
            options: b"{}",
            credential: None,
            at: 1,
        })
        .unwrap();
    let job = s
        .set_import_phase(job.id, job.revision, Phase::Ready, 1)
        .unwrap();
    let job = s
        .set_import_phase(job.id, job.revision, Phase::Reading, 1)
        .unwrap();
    // The import's own decision holds the hash it names.
    let hashes = [h];
    let hits = [hold(&hashes, "L-1", 1_000, false)];
    let records = [ImportRecord::Candidate(ImportCandidate {
        hash: InfoHash(h),
        hash_v2: None,
        name: Some(b"Synthetic Imported Name"),
        size: None,
        privacy: Privacy::Unknown,
        source_at: None,
        decision: Decision {
            hits: &hits,
            marks: 0,
            matched: Some(h),
            core_beneath: false,
        },
    })];
    s.commit_import_batch(&ImportBatch {
        job: job.id,
        seq: 1,
        position: b"pos",
        source: src,
        source_bytes: 1,
        at: 1,
        class_gen: None,
        lists_epoch: None,
        records: &records,
    })
    .unwrap();
    assert!(s.torrent(id).unwrap().is_none());
    assert!(s.quarantined(10).unwrap().iter().any(|q| q.hash == h));
    assert_eq!(held_sig(&s, h), None);
    assert!(s.confirm_cs(&h, 0, 5).unwrap().sigs.is_empty());
    assert!(cs_sigs(&s).is_empty());
}

/// A synthetic hybrid info dict: one file of `len` bytes, v1 and v2.
fn hybrid_dict(name: &str, len: i64) -> Vec<u8> {
    let tree = d(vec![(
        name,
        d(vec![(
            "",
            d(vec![
                ("length", OwnedValue::Int(len)),
                ("pieces root", OwnedValue::Bytes(vec![5; 32])),
            ]),
        )]),
    )]);
    let pieces = (len + 16_383) / 16_384;
    to_vec(&d(vec![
        ("file tree", tree),
        ("length", OwnedValue::Int(len)),
        ("meta version", OwnedValue::Int(2)),
        ("name", OwnedValue::Bytes(name.as_bytes().to_vec())),
        ("piece length", OwnedValue::Int(16_384)),
        ("pieces", OwnedValue::Bytes(vec![0; pieces as usize * 20])),
    ]))
}

#[test]
fn a_hybrid_reported_by_both_hashes_links_its_signature_to_each() {
    let mut s = mem();
    let raw = hybrid_dict("synthetic.hybrid", 60 << 20);
    let info = Info::parse(&raw).unwrap();
    let hs: Vec<[u8; 20]> = info.swarm_hashes().map(|h| h.0).collect();
    assert_eq!(hs.len(), 2, "a hybrid");
    s.insert(&[NewTorrent {
        info: &info,
        raw_info: Some(&raw),
        discovered_at: 1,
        metadata_at: 1,
        extra_flags: 0,
        source: DHT,
    }])
    .unwrap();
    let want = sig_of(&[60 << 20]).unwrap();
    assert_eq!(s.report_cs_hashes(&hs, 1, 20).unwrap().sigs, [want]);
    // Either entry alone keeps it.
    assert_eq!(s.remove_cs(&hs[..1]).unwrap(), (1, vec![]));
    assert_eq!(cs_sigs(&s), [want]);
    assert_eq!(s.remove_cs(&hs[1..]).unwrap(), (1, vec![want]));
}
