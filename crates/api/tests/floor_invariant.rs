//! X-filter03-fix's invariant, over random interleavings: no torrent the
//! store holds, the search index finds or an export reads (it reads the
//! store) is under a hash in the floor, whichever form the hash takes (a
//! hybrid's v1 or its truncated v2), and once the core re-judge settles
//! none has a specific payload the floor's signatures name. The steps are
//! the floor growing (a config file, a floor-marked list, a report, a
//! payload signature), intake (judged at one step, written at a later
//! one), a snapshot and a restore of it, a crash and restart, and a
//! torrent stored behind the floor's back before this build starts again.
//! Each restart runs what a start runs: the config files synced, the
//! start-up sweep, and the core re-judge to its end.
//!
//! X-filter03-fix-b's, over the same steps and another dropping list that
//! isn't part of the floor, which grows with the engine reloaded at once
//! or later: no reader serves a torrent waiting to be judged (the store's
//! reads for every page, feed and export, and the search index), none
//! under that list's hashes is ever served, and once the waiting ones are
//! judged none is stored under them.
//!
//! X-filter03-fix-c's, over the same steps and a hybrid's row that carries
//! one of its forms only: once a dict verified here has paired the two
//! forms, a hold on either covers both, so no torrent stored or indexed
//! under one form carries the other's floor hash, and once judged none is
//! stored under the dropping list through its partner.

use std::path::{Path, PathBuf};

use lodestar_bencode::{OwnedValue, to_vec};
use std::sync::{Arc, Mutex};

use lodestar_filter::{Core, CsList, Engine, Handle, Lists, Sealer, Switches};
use lodestar_metainfo::Info;
use lodestar_pipeline::enrich::Backfill;
use lodestar_pipeline::{StoreFilter, core_rejudge, load_filter};
use lodestar_search::hashes::{Hash, HashIds, Resolved};
use lodestar_search::{CancelToken, SearchIndex};
use lodestar_store::{
    NewSubscription, Prepared, PreparedTorrent, Refresh, SourceId, Store, StoreConfig, WriteBatch,
};
use proptest::prelude::*;

/// Torrents the steps pick from.
const N: u8 = 6;
const T: i64 = 1_700_000_000;

/// Torrent `k`: a hybrid when `k` is odd, so it's announced under two
/// hashes; a specific payload (60 files of 1 MiB) when `k % 4 < 2`, else
/// two small files no signature matches on.
fn raw(k: u8) -> Vec<u8> {
    let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
    let n = if k % 4 < 2 { 60 } else { 2 };
    let len = if k % 4 < 2 { 1 << 20 } else { 1 << 16 };
    let files: Vec<OwnedValue> = (0..n)
        .map(|i| {
            OwnedValue::Dict(
                [
                    (b"length".to_vec(), OwnedValue::Int(len + i64::from(k))),
                    (
                        b"path".to_vec(),
                        OwnedValue::List(vec![b(format!("part{i:02}.bin").as_bytes())]),
                    ),
                ]
                .into_iter()
                .collect(),
            )
        })
        .collect();
    let mut entries = vec![
        (b"files".to_vec(), OwnedValue::List(files)),
        (b"name".to_vec(), b(format!("Plain.Set.{k}").as_bytes())),
        (b"piece length".to_vec(), OwnedValue::Int(1 << 20)),
        (b"pieces".to_vec(), b(&[k; 20])),
    ];
    if k % 2 == 1 {
        // A consistent hybrid: the tree lists the same files.
        let leaf = || {
            OwnedValue::Dict(
                [(
                    b"".to_vec(),
                    OwnedValue::Dict(
                        [
                            (b"length".to_vec(), OwnedValue::Int(len + i64::from(k))),
                            (b"pieces root".to_vec(), b(&[k; 32])),
                        ]
                        .into_iter()
                        .collect(),
                    ),
                )]
                .into_iter()
                .collect(),
            )
        };
        let tree = (0..n)
            .map(|i| (format!("part{i:02}.bin").into_bytes(), leaf()))
            .collect();
        entries.push((b"file tree".to_vec(), OwnedValue::Dict(tree)));
        entries.push((b"meta version".to_vec(), OwnedValue::Int(2)));
    }
    to_vec(&OwnedValue::Dict(entries.into_iter().collect()))
}

/// Torrent `k`'s swarm hashes: its v1 hash, and a hybrid's truncated v2.
fn hashes(k: u8) -> Vec<[u8; 20]> {
    let raw = raw(k);
    let info = Info::parse(&raw).unwrap();
    info.swarm_hashes().map(|h| h.0).collect()
}

/// Torrent `k`'s payload signature, as the core computes it.
fn sig(k: u8) -> lodestar_filter::PayloadSig {
    let raw = raw(k);
    let info = Info::parse(&raw).unwrap();
    let files = lodestar_classify::file_infos(
        &info.files,
        info.name.encoding,
        lodestar_classify::payload::Layout::of(&info),
    );
    lodestar_filter::payload_sig(&files).unwrap()
}

#[derive(Debug, Clone)]
enum Step {
    /// Intake judges torrent `k` now (left out if the floor holds it)...
    Judge(u8),
    /// ...and writes everything judged so far, later.
    Write,
    /// A config file gains torrent `k`'s hash in form `form`.
    File(u8, bool),
    /// The floor-marked list's next version gains it.
    List(u8, bool),
    /// The other dropping list's next version gains it; the engine is
    /// loaded again at once, or only at the next change or start.
    Plain(u8, bool, bool),
    /// It's reported.
    Report(u8, bool),
    /// Its payload signature joins the floor.
    Sig(u8),
    Snapshot,
    /// The snapshot is put back over the store as a file, then a start.
    Restore,
    /// The process stops at once, then a start.
    Crash,
    /// Torrent `k` is stored behind the floor's back meanwhile, then this
    /// build starts.
    Downgrade(u8),
    /// Torrent `k`'s row, if stored, carries one of its forms only, then
    /// this build starts.
    Half(u8, bool),
}

fn step() -> impl Strategy<Value = Step> {
    let k = 0..N;
    prop_oneof![
        3 => k.clone().prop_map(Step::Judge),
        3 => Just(Step::Write),
        2 => (k.clone(), any::<bool>()).prop_map(|(k, f)| Step::File(k, f)),
        2 => (k.clone(), any::<bool>()).prop_map(|(k, f)| Step::List(k, f)),
        2 => (k.clone(), any::<bool>(), any::<bool>()).prop_map(|(k, f, r)| Step::Plain(k, f, r)),
        1 => (k.clone(), any::<bool>()).prop_map(|(k, f)| Step::Report(k, f)),
        1 => k.prop_map(Step::Sig),
        1 => Just(Step::Snapshot),
        1 => Just(Step::Restore),
        1 => Just(Step::Crash),
        1 => (0..N).prop_map(Step::Downgrade),
        // Only hybrids have two forms.
        2 => (0..N / 2, any::<bool>()).prop_map(|(i, f)| Step::Half(2 * i + 1, f)),
    ]
}

/// The shipped core, as a start loads it before the store's entries.
fn engine() -> Arc<Handle> {
    Arc::new(Handle::new(Engine::new(Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    ))))
}

struct World {
    dir: tempfile::TempDir,
    store: Option<Store>,
    index: SearchIndex,
    taken: Taken,
    writer: lodestar_search::Indexer,
    filter: Arc<Handle>,
    /// What the config file lists: outside the store, as a file is.
    file: Vec<[u8; 20]>,
    /// The floor-marked list's entries upstream, also outside the store.
    upstream: Vec<[u8; 20]>,
    list: i64,
    /// The other dropping list, and its entries upstream.
    plain: i64,
    plain_upstream: Vec<[u8; 20]>,
    /// Judged, not written yet: lost in a crash.
    judged: Vec<Prepared>,
    /// The lists epoch of the oldest engine that judged them.
    judged_epoch: Option<i64>,
    snapshot: Option<PathBuf>,
}

fn db(dir: &Path) -> PathBuf {
    dir.join("t.db")
}

/// Which torrents the index took under which hashes, kept beside it: the
/// store can't say what a document of a deleted torrent was under, and a
/// check that the index lets it go must not ask the store.
type Taken = Arc<Mutex<Resolved>>;

/// An empty index whose look-ups read `taken`, emptied.
fn index_of(taken: &Taken) -> SearchIndex {
    taken.lock().unwrap().clear();
    SearchIndex::in_memory()
        .unwrap()
        .with_hash_ids(Arc::new(FromTaken(taken.clone())))
}

struct FromTaken(Taken);

impl HashIds for FromTaken {
    fn ids(&self, hashes: &[Hash], cancel: &CancelToken) -> lodestar_search::Result<Resolved> {
        self.0.lock().unwrap().ids(hashes, cancel)
    }
}

impl World {
    fn new() -> World {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(db(dir.path()), StoreConfig::default()).unwrap();
        store
            .seed_core_marker(lodestar_filter::CORE_VERSION)
            .unwrap();
        let list = store
            .add_subscription(&NewSubscription {
                url: "https://lists.invalid/floor",
                name: "floor",
                kind: 0,
                format: Some("hashes"),
                action: 0,
                floor: true,
                interval_secs: 86_400,
            })
            .unwrap();
        let plain = store
            .add_subscription(&NewSubscription {
                url: "https://lists.invalid/plain",
                name: "plain",
                kind: 0,
                format: Some("hashes"),
                action: 4,
                floor: false,
                interval_secs: 86_400,
            })
            .unwrap();
        let taken = Taken::default();
        let index = index_of(&taken);
        let writer = index.writer(15 << 20).unwrap();
        let mut w = World {
            dir,
            store: Some(store),
            index,
            taken,
            writer,
            filter: engine(),
            file: Vec::new(),
            upstream: Vec::new(),
            list,
            plain,
            plain_upstream: Vec::new(),
            judged: Vec::new(),
            judged_epoch: None,
            snapshot: None,
        };
        w.start();
        w
    }

    fn store(&mut self) -> &mut Store {
        self.store.as_mut().unwrap()
    }

    /// What a start runs: the config file synced, the start-up sweep, the
    /// engine loaded from the store, and the core re-judge to its end.
    fn start(&mut self) {
        let file = self.file.clone();
        let store = self.store();
        store.sync_floor_file("blocklist.txt", &file, T).unwrap();
        store.sweep_held_stored().unwrap();
        store.put_aside_unjudged().unwrap();
        let filter = engine();
        load_filter(&filter, &StoreFilter::read(store).unwrap());
        lodestar_filter::lists::apply(store, &filter, &Default::default()).unwrap();
        self.filter = filter;
        self.settle();
    }

    /// Runs the core re-judge to its end, as the writer does in the
    /// background.
    fn settle(&mut self) {
        let sealer = Sealer::new(&[9; 32]);
        let filter = self.filter.clone();
        let store = self.store.as_mut().unwrap();
        let ctx = Backfill {
            filter: Some(&filter),
            sealer: Some(&sealer),
            quarantine_secs: 30 * 86_400,
            adult: Default::default(),
        };
        let mut after = 0;
        for _ in 0..10_000 {
            match core_rejudge::judge_pending(store, &filter, after, 64, &ctx, None, &|_, _| {})
                .unwrap()
            {
                Some(b) if b.engine_behind => break,
                Some(b) if b.wrapped => after = 0,
                Some(b) => after = b.last,
                None => break,
            }
        }
        for _ in 0..10_000 {
            match core_rejudge::rejudge_stored(store, &filter, 64, &ctx, &|_, _| {}).unwrap() {
                Some(b) if !b.finished => {}
                _ => return,
            }
        }
        panic!("the re-judge ends");
    }

    /// Before the index follows the store: records the hashes each stored
    /// torrent is under now. One no longer stored keeps its last.
    fn take_hashes(&mut self) {
        let mut rows: Vec<(i64, Vec<Hash>)> = Vec::new();
        {
            let store = self.store();
            for id in store.ids_after(0, 10_000).unwrap() {
                let row = store.torrent_any(id).unwrap().unwrap();
                let mut own = vec![row.info_hash.0];
                own.extend(row.info_hash_v2.map(|h| h.truncated().0));
                rows.push((id, own));
            }
        }
        let mut taken = self.taken.lock().unwrap();
        for (id, own) in rows {
            let id = id as u64;
            taken.values_mut().for_each(|ids| ids.retain(|i| *i != id));
            for h in own {
                let ids = taken.entry(h).or_default();
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
    }

    /// The store and the index after a restore: the index is built again
    /// from the restored store, as a rollback does.
    fn reopen(&mut self) {
        self.store = Some(Store::open(db(self.dir.path()), StoreConfig::default()).unwrap());
        self.index = index_of(&self.taken);
        self.writer = self.index.writer(15 << 20).unwrap();
    }

    fn form(k: u8, v2: bool) -> [u8; 20] {
        let hs = hashes(k);
        if v2 { *hs.last().unwrap() } else { hs[0] }
    }

    fn apply(&mut self, s: &Step) {
        match *s {
            Step::Judge(k) => {
                let raw = raw(k);
                let info = Info::parse(&raw).unwrap();
                let keys: Vec<[u8; 20]> = info.swarm_hashes().map(|h| h.0).collect();
                let engine = self.filter.current();
                if engine.blocked_hash(&keys).is_none() {
                    let epoch = engine.lists_epoch;
                    self.judged_epoch = Some(self.judged_epoch.map_or(epoch, |e| e.min(epoch)));
                    let p = self.store().preparer().prepare(&info, Some(&raw)).unwrap();
                    self.judged.push(p);
                }
            }
            Step::Write => {
                let judged = std::mem::take(&mut self.judged);
                let lists_epoch = self.judged_epoch.take();
                let pts: Vec<PreparedTorrent<'_>> = judged
                    .iter()
                    .map(|p| PreparedTorrent {
                        torrent: p,
                        discovered_at: T,
                        metadata_at: T,
                        extra_flags: 0,
                        source: SourceId::new(0).unwrap(),
                        verified: true,
                    })
                    .collect();
                self.store
                    .as_mut()
                    .unwrap()
                    .write(&WriteBatch {
                        prepared: &pts,
                        lists_epoch,
                        ..WriteBatch::default()
                    })
                    .unwrap();
            }
            Step::Plain(k, v2, reload) => {
                self.plain_upstream.push(World::form(k, v2));
                let data: Vec<u8> = self.plain_upstream.iter().flatten().copied().collect();
                let (list, entries) = (self.plain, self.plain_upstream.len() as i64);
                self.store()
                    .record_refresh(
                        list,
                        T,
                        &Refresh::Updated {
                            data: &data,
                            entries,
                            etag: None,
                            last_modified: None,
                        },
                    )
                    .unwrap();
                if reload {
                    self.reload();
                }
            }
            Step::File(k, v2) => {
                self.file.push(World::form(k, v2));
                let file = self.file.clone();
                self.store()
                    .sync_floor_file("blocklist.txt", &file, T)
                    .unwrap();
                self.reload();
            }
            Step::List(k, v2) => {
                self.upstream.push(World::form(k, v2));
                let data: Vec<u8> = self.upstream.iter().flatten().copied().collect();
                let (list, entries) = (self.list, self.upstream.len() as i64);
                self.store()
                    .record_refresh(
                        list,
                        T,
                        &Refresh::Updated {
                            data: &data,
                            entries,
                            etag: None,
                            last_modified: None,
                        },
                    )
                    .unwrap();
                self.reload();
            }
            Step::Report(k, v2) => {
                self.store()
                    .floor_hashes(&[World::form(k, v2)], 1, T)
                    .unwrap();
                self.reload();
            }
            Step::Sig(k) => {
                self.store().add_cs_sig(sig(k).sig, T).unwrap();
                self.reload();
            }
            Step::Snapshot => {
                let path = self.dir.path().join("snap.db");
                let _ = std::fs::remove_file(&path);
                self.store()
                    .connection()
                    .execute("VACUUM INTO ?1", [path.to_string_lossy()])
                    .unwrap();
                self.snapshot = Some(path);
            }
            Step::Restore => {
                let Some(snap) = self.snapshot.clone() else {
                    return;
                };
                self.store = None;
                self.judged.clear();
                self.judged_epoch = None;
                let db = db(self.dir.path());
                for ext in ["-wal", "-shm"] {
                    let mut p = db.clone().into_os_string();
                    p.push(ext);
                    let _ = std::fs::remove_file(p);
                }
                std::fs::copy(&snap, &db).unwrap();
                self.reopen();
                self.start();
            }
            Step::Crash => {
                self.store = None;
                self.judged.clear();
                self.judged_epoch = None;
                self.reopen();
                self.start();
            }
            Step::Downgrade(k) => {
                self.judged.clear();
                self.judged_epoch = None;
                // Behind the floor's back: a row written straight to the
                // table, as no write path of this build would.
                let hs = hashes(k);
                let v2 = hs.get(1).map(|h| {
                    let mut v = [k; 32];
                    v[..20].copy_from_slice(h);
                    v
                });
                self.store()
                    .connection()
                    .execute(
                        "INSERT OR IGNORE INTO torrents (info_hash, info_hash_v2, name, size,
                             piece_len, piece_count, file_count, info_size, flags,
                             discovered_at, metadata_at, last_seen_at)
                         VALUES (?1, ?2, 'x', 1, 1, 1, 1, 1, 0, 1, 1, 1)",
                        lodestar_store::rusqlite::params![&hs[0][..], v2.as_ref().map(|v| &v[..])],
                    )
                    .unwrap();
                self.store = None;
                self.reopen();
                self.start();
            }
            Step::Half(k, v2) => {
                self.judged.clear();
                self.judged_epoch = None;
                let hs = hashes(k);
                let keep = World::form(k, v2);
                self.store()
                    .connection()
                    .execute(
                        "UPDATE OR IGNORE torrents SET info_hash = ?3, info_hash_v2 = NULL
                         WHERE info_hash = ?1 OR substr(info_hash_v2, 1, 20) = ?2",
                        [&hs[0][..], &hs[hs.len() - 1][..], &keep[..]],
                    )
                    .unwrap();
                self.store = None;
                self.reopen();
                self.start();
            }
        }
        self.take_hashes();
        self.writer
            .catch_up(self.store.as_mut().unwrap(), 10_000)
            .unwrap();
        self.writer.commit().unwrap();
        self.index.refresh().unwrap();
    }

    /// The engine follows the store, as the API's reload does after a
    /// change, and the writer then looks at the core pass again.
    fn reload(&mut self) {
        let store = self.store.as_mut().unwrap();
        let filter = engine();
        load_filter(&filter, &StoreFilter::read(store).unwrap());
        lodestar_filter::lists::apply(store, &filter, &Default::default()).unwrap();
        self.filter = filter;
    }

    /// Every hash the floor holds now, as the store records it.
    fn floor(&mut self) -> Vec<[u8; 20]> {
        let list = self.list;
        let store = self.store();
        let mut out: Vec<[u8; 20]> = store
            .filter_state()
            .unwrap()
            .cs_hashes
            .into_iter()
            .map(|(h, _)| h)
            .collect();
        if let Some(data) = store.subscription_data(list, false).unwrap() {
            out.extend(
                data.chunks_exact(20)
                    .map(|c| <[u8; 20]>::try_from(c).unwrap()),
            );
        }
        out.extend(
            store
                .pending_floor_of(&lodestar_store::FloorSource::List(list))
                .unwrap(),
        );
        out
    }

    fn check(&mut self, settled: bool) -> Result<(), TestCaseError> {
        let floor = self.floor();
        let plain = self.plain;
        let listed: Vec<[u8; 20]> = self
            .store()
            .subscription_data(plain, false)
            .unwrap()
            .map(|d| {
                d.chunks_exact(20)
                    .map(|c| <[u8; 20]>::try_from(c).unwrap())
                    .collect()
            })
            .unwrap_or_default();
        let latest: Vec<i64> = self
            .store()
            .latest(100)
            .unwrap()
            .iter()
            .map(|r| r.id)
            .collect();
        // The waiting ones are judged once the engine caught up.
        let current = self.filter.current().lists_epoch >= self.store().lists_epoch().unwrap();
        let sigs = self.store().filter_state().unwrap().cs_sigs;
        for k in 0..N {
            let hs = hashes(k);
            let id = self
                .store()
                .find(&lodestar_metainfo::InfoHash(hs[0]))
                .unwrap();
            if let Some(id) = id {
                let row = self.store().torrent_any(id).unwrap().unwrap();
                let served = self.store().torrent(id).unwrap().is_some() || latest.contains(&id);
                let indexed = self
                    .index
                    .find_hash(&lodestar_metainfo::InfoHash(hs[0]))
                    .unwrap()
                    .is_some();
                let waiting = row.flags & lodestar_store::flags::LIST_PENDING != 0;
                prop_assert!(
                    !(waiting && (served || indexed)),
                    "torrent {k} waits to be judged: served {served}, indexed {indexed}"
                );
                let on_list = hs.iter().any(|h| listed.contains(h));
                prop_assert!(
                    !(on_list && (served || indexed)),
                    "torrent {k} under the dropping list: served {served}, indexed {indexed}"
                );
                prop_assert!(
                    !(settled && current && on_list),
                    "torrent {k} still stored under the dropping list once judged"
                );
            }
            let stored = self
                .store()
                .find(&lodestar_metainfo::InfoHash(hs[0]))
                .unwrap()
                .is_some();
            let indexed = self
                .index
                .find_hash(&lodestar_metainfo::InfoHash(hs[0]))
                .unwrap()
                .is_some();
            let floored = hs.iter().any(|h| floor.contains(h));
            prop_assert!(
                !(floored && (stored || indexed)),
                "torrent {k} under a floor hash: stored {stored}, indexed {indexed}"
            );
            // Each form on its own: a row under one form only is held by
            // what holds the other once the two are paired.
            let paired = hs.len() == 2
                && self
                    .store()
                    .connection()
                    .query_row(
                        "SELECT EXISTS (SELECT 1 FROM swarm_pair_keys
                         WHERE k = pair_k(?1) AND pair_open(?1, sealed) = ?2)",
                        [&hs[0][..], &hs[1][..]],
                        |r| r.get::<_, bool>(0),
                    )
                    .unwrap();
            for f in &hs {
                let Some(id) = self.store().find(&lodestar_metainfo::InfoHash(*f)).unwrap() else {
                    continue;
                };
                let row = self.store().torrent_any(id).unwrap().unwrap();
                let mut own = vec![row.info_hash.0];
                own.extend(row.info_hash_v2.map(|h| h.truncated().0));
                let covers: Vec<[u8; 20]> = if paired { hs.clone() } else { own };
                let indexed = self
                    .index
                    .find_hash(&lodestar_metainfo::InfoHash(row.info_hash.0))
                    .unwrap()
                    .is_some();
                let served = self.store().torrent(id).unwrap().is_some() || latest.contains(&id);
                prop_assert!(
                    !covers.iter().any(|h| floor.contains(h)),
                    "torrent {k}'s row under one form is held by the other's floor hash"
                );
                let on_list = covers.iter().any(|h| listed.contains(h));
                prop_assert!(
                    !(on_list && (served || indexed)),
                    "torrent {k}'s row under the dropping list through its pair: \
                     served {served}, indexed {indexed}"
                );
                prop_assert!(
                    !(settled && current && on_list),
                    "torrent {k}'s row still stored under the dropping list through its pair"
                );
            }
            let s = sig(k);
            if settled && s.specific && sigs.contains(&s.sig) {
                prop_assert!(
                    !stored && !indexed,
                    "torrent {k}'s specific payload is floored"
                );
            }
        }
        Ok(())
    }
}

proptest! {
    #![proptest_config(ProptestConfig { cases: 64, ..ProptestConfig::default() })]
    #[test]
    fn nothing_stored_or_indexed_is_under_the_floor(steps in prop::collection::vec(step(), 1..24)) {
        let mut w = World::new();
        for s in &steps {
            w.apply(s);
            // Hash holds hold at once; a signature holds once the core
            // re-judge (the writer's background pass) reaches it.
            w.check(false)?;
            w.settle();
            w.take_hashes();
            w.writer.catch_up(w.store.as_mut().unwrap(), 10_000).unwrap();
            w.writer.commit().unwrap();
            w.index.refresh().unwrap();
            w.check(true)?;
        }
    }
}

/// The pairing case on its own, for each way the floor grows and each
/// form: a hybrid fetched and verified here, its row then carrying one
/// form only, and the floor or the dropping list gaining the other form.
#[test]
fn a_row_under_one_form_follows_a_hold_on_the_other() {
    for v2 in [false, true] {
        for grow in 0..4 {
            let mut w = World::new();
            let held = World::form(1, !v2);
            let steps = [
                Step::Judge(1),
                Step::Write,
                Step::Half(1, v2),
                match grow {
                    0 => Step::File(1, !v2),
                    1 => Step::List(1, !v2),
                    2 => Step::Report(1, !v2),
                    _ => Step::Plain(1, !v2, true),
                },
            ];
            for s in &steps {
                w.apply(s);
                w.check(false).unwrap();
            }
            w.settle();
            w.check(true).unwrap();
            let left = w.store().find(&lodestar_metainfo::InfoHash(held)).unwrap();
            assert!(left.is_none(), "{v2} {grow}: nothing under the held form");
        }
    }
}
