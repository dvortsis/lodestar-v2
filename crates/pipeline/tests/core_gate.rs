//! The core re-judge under the core gate, batch by batch: a core rule
//! switched on serves nothing until a second phase from the first stored
//! torrent judges it; a batch the breaker stops puts what wouldn't read
//! aside, so the gate moving past it never serves it unjudged; and the
//! phase that judges again only the breaker's ranges lifts the gate.

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_filter::{Core, CsList, Engine, Handle, Lists, Sealer, Switches, TermSet};
use lodestar_pipeline::core_rejudge::{BREAKER_ROWS, rejudge_stored};
use lodestar_pipeline::enrich::Backfill;
use lodestar_store::{NewTorrent, SourceId, Store, StoreConfig, flags};

fn add(store: &mut Store, name: &str) -> i64 {
    let raw = to_vec(&OwnedValue::Dict(
        [
            (b"length".to_vec(), OwnedValue::Int(1 << 30)),
            (
                b"name".to_vec(),
                OwnedValue::Bytes(name.as_bytes().to_vec()),
            ),
            (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
            (b"pieces".to_vec(), OwnedValue::Bytes(vec![0; 20])),
        ]
        .into_iter()
        .collect(),
    ));
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id()
}

fn filter() -> Handle {
    let lists = Lists {
        sexual: TermSet::default(),
        child_roles: TermSet::default(),
        codes: TermSet::default(),
    };
    Handle::new(Engine::new(Core::new(
        lists,
        CsList::default(),
        Switches::default(),
    )))
}

fn served(store: &Store, ids: &[i64]) -> Vec<bool> {
    ids.iter()
        .map(|id| store.torrent(*id).unwrap().is_some())
        .collect()
}

fn pending(store: &Store, id: i64) -> bool {
    store.torrent_any(id).unwrap().unwrap().flags & flags::LIST_PENDING != 0
}

#[test]
fn the_re_judge_serves_in_id_order_and_lifts_the_gate() {
    let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
    store.register_source("dht", "1", 1).unwrap();
    // A run the breaker stops, then torrents that read.
    let n = BREAKER_ROWS + 4;
    let bad: Vec<i64> = (0..n)
        .map(|i| add(&mut store, &format!("Bad.{i}.mkv")))
        .collect();
    let good: Vec<i64> = (0..3)
        .map(|i| add(&mut store, &format!("Good.{i}.mkv")))
        .collect();
    let filter = filter();
    let sealer = Sealer::new(&[9; 32]);
    let ctx = Backfill {
        filter: Some(&filter),
        sealer: Some(&sealer),
        quarantine_secs: 86_400,
        adult: Default::default(),
    };
    // Judged by today's core, then a rule switched on.
    while rejudge_stored(&mut store, &filter, n, &ctx, &|_, _| {})
        .unwrap()
        .is_some_and(|b| !b.finished)
    {}
    // The run won't read from here on.
    store
        .connection()
        .execute(
            "UPDATE torrent_files SET codec = 250 WHERE torrent_id <= ?1",
            [*bad.last().unwrap()],
        )
        .unwrap();
    store.set_core_switch("CS-3a", false).unwrap();
    store.set_core_switch("CS-3a", true).unwrap();
    let epoch = store.filter_state().unwrap().core_epoch;
    filter.update_engine(|e| e.core_epoch = epoch);
    assert_eq!(served(&store, &good), [false; 3], "at the change");
    // No torrent here has a claim: the re-judge alone moves the gate.
    assert!(
        store
            .set_core_gate_claims(lodestar_store::GATE_DONE, epoch)
            .unwrap()
    );

    let mut seen_phase_two = false;
    for _ in 0..64 {
        let step = rejudge_stored(&mut store, &filter, n, &ctx, &|_, _| {});
        let Ok(Some(b)) = step else { break };
        let gate = store.core_gate_progress().unwrap();
        match gate {
            Some(g) if g.phase < 2 => {
                assert_eq!(served(&store, &good), [false; 3], "the first phase");
            }
            Some(g) => {
                seen_phase_two = true;
                for (id, s) in good.iter().zip(served(&store, &good)) {
                    assert_eq!(s, *id <= g.after, "in id order: {id}");
                }
            }
            None => break,
        }
        if b.waiting || b.finished {
            break;
        }
    }
    assert!(seen_phase_two);
    // The breaker's ranges alone are left: the gate is lifted, and what
    // wouldn't read waits to be judged.
    assert_eq!(store.core_gate_progress().unwrap(), None);
    assert_eq!(served(&store, &good), [true; 3]);
    assert!(bad.iter().all(|id| pending(&store, *id)));
    assert!(served(&store, &bad).iter().all(|s| !s));
}
