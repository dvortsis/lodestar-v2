//! The verify feeder (X-import-verify-refetch): imports whose metadata
//! isn't verified get their info dicts fetched, so a verified dict
//! upgrades them (IMP-01), at a bounded rate.
//!
//! - **What's wanted** is the store's predicate ([`lodestar_store::wanted`]):
//!   an import not yet verified, whose key may be looked up in public.
//!   Nothing is kept in memory but the keys in flight.
//! - **Three ways in.** First the rows a person has just opened
//!   ([`Opened::ask`], X-verify-opened-first), so what people look at
//!   doesn't wait for a pass of months. Then the rows the crawler sees
//!   again (the writer
//!   offers every touched id, [`Sightings::offer`]): a swarm that's seen
//!   is alive. Then a walk over every row by id ([`Store::wanted_between`]),
//!   [`SPAN`] ids a read, so a dead swarm still gets one try a pass. The
//!   walk's place is saved, so a restart carries on. Once it reaches the
//!   highest id it rests [`REST_SECS`] before starting over; rows stored
//!   meanwhile are still read as they come.
//!   However many are seen again, the walk keeps one place in
//!   [`WALK_SHARE`] of those in flight, so it never stands still
//!   (X-verify-feed-share).
//! - **Checked off the writer.** The writer only offers ids, with a
//!   `try_send` that never waits: a full queue drops the id and counts it.
//!   The feeder reads each on its own connection, never in the writer's
//!   transaction (measured: a check there cost the touch path 8–12 %).
//! - **Queued as a refetch.** A key is leased to the built-in worker with
//!   the refetch cohort and strategy, only if it's free
//!   ([`LeaseAuthority::restore_if_free`]): outside the crawl's funnel,
//!   never leased to a remote worker (its lease is local-only), and in the
//!   fetch pool given one lookup and a bounded share of the lookups that
//!   can run at once (`lodestar_sources::pool::WANTED`). At most [`window`] keys are in
//!   flight at once, so the pool holds only what its share can start.
//! - **Counted** when the lease ends: no longer wanted (upgraded), or still
//!   wanted (lost: no peers, no dict, or a dict that wasn't the import's).
//!
//! [`LeaseAuthority::restore_if_free`]: lodestar_cluster::LeaseAuthority::restore_if_free
//! [`Store::wanted_between`]: lodestar_store::Store::wanted_between

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use lodestar_cluster::{RestoredLease, Token, WorkerId};
use lodestar_filter::{Handle, HeldSet};
use lodestar_metainfo::InfoHash;
use lodestar_sources::pool::{PoolConfig, wanted_ceiling};
use lodestar_sources::{Discovery, Found};
use lodestar_store::wanted::{Walk, Wanted};
use lodestar_store::{SourceId, Store};
use tokio::sync::mpsc;
use tokio::sync::mpsc::error::TrySendError;

use crate::coordinator::Coordinator;
use crate::strategy;
use crate::worker::WorkerLeases;

/// Sighted ids waiting to be checked, at most; and the sighted ids
/// queued lately, remembered so a swarm the crawler keeps seeing isn't
/// queued again within [`SIGHTING_RETRY_SECS`].
pub const SIGHTINGS: usize = 100_000;

/// Sighted ids the feeder takes off the queue in one tick, at most: what
/// it hasn't examined yet waits for the next tick, ahead of the queue.
/// Examining stops once there's no room left, so a tick reads at most
/// this many rows for sightings, however many are mostly not wanted.
pub const SIGHTING_BUDGET: usize = 10_000;

/// How soon a sighted or opened row may be queued again after either: a
/// day.
pub const SIGHTING_RETRY_SECS: i64 = 86_400;

/// Opened ids waiting for the feeder, at most: past that one is dropped,
/// and opening the torrent again asks again.
pub const OPENED: usize = 256;

/// Ids the walk reads at a time, wanted or not.
pub const SPAN: i64 = 1_000;

/// The walk always gets one place in this many of [`window`]. The rest
/// go to sightings first, and either takes what the other leaves.
pub const WALK_SHARE: usize = 4;

/// Windows the walk reads in one tick, at most.
const WINDOWS_PER_TICK: usize = 8;

/// How long the walk rests after a pass before starting over: 30 days
/// (the runner's rate ruling, `docs/owner-decisions.md` §2.26).
pub const REST_SECS: i64 = 30 * 86_400;

/// How often the feeder tops the pool up.
pub const TICK: Duration = Duration::from_secs(2);

/// Keys in flight at most: twice the pool's ceiling for them, so a slot
/// that frees finds a key waiting, and the pool never holds a backlog the
/// feeder could have left in the store.
pub fn window(pool: &PoolConfig) -> usize {
    wanted_ceiling(pool) * 2
}

/// What the feeder did, for the metrics.
#[derive(Debug, Default)]
pub struct VerifyStats {
    /// Keys queued because somebody opened the torrent.
    pub queued_opened: AtomicU64,
    /// Keys queued from the crawler's sightings.
    pub queued_sighting: AtomicU64,
    /// Keys queued from the walk.
    pub queued_sweep: AtomicU64,
    /// Queued keys whose lease ended with the row upgraded.
    pub upgraded: AtomicU64,
    /// Queued keys whose lease ended with the row still wanted.
    pub lost_no_metadata: AtomicU64,
    /// Sighted ids dropped because the queue was full.
    pub lost_queue_full: AtomicU64,
    /// The walk's place, and the highest stored id it last saw.
    pub cursor: AtomicU64,
    pub max_id: AtomicU64,
    /// Keys in flight now.
    pub in_flight: AtomicU64,
}

/// The writer's side: offers each touched row's id.
#[derive(Debug, Clone)]
pub struct Sightings {
    tx: mpsc::Sender<i64>,
    stats: Arc<VerifyStats>,
}

impl Sightings {
    /// Offers a touched row's id. Never waits: with the queue full, the id
    /// is dropped and counted (`verify_feed_lost_total{reason="queue_full"}`).
    pub fn offer(&self, id: i64) {
        if let Err(TrySendError::Full(_)) = self.tx.try_send(id) {
            self.stats.lost_queue_full.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// The server's side: asks for a torrent somebody has opened.
#[derive(Debug, Clone)]
pub struct Opened(mpsc::Sender<i64>);

impl Opened {
    /// Asks for row `id` next, if it's an import that wants its metadata:
    /// the feeder checks that, and everything else, as for any row. Never
    /// waits: with the queue full, the id is dropped.
    pub fn ask(&self, id: i64) {
        let _ = self.0.try_send(id);
    }
}

/// The opened torrents' queue: the server's end, and the feeder's.
pub fn opened() -> (Opened, mpsc::Receiver<i64>) {
    let (tx, rx) = mpsc::channel(OPENED);
    (Opened(tx), rx)
}

/// The sightings queue: the writer's end, and the feeder's.
pub fn sightings(stats: Arc<VerifyStats>) -> (Sightings, mpsc::Receiver<i64>) {
    let (tx, rx) = mpsc::channel(SIGHTINGS);
    (Sightings { tx, stats }, rx)
}

/// Everything the feeder needs.
pub(crate) struct Feed {
    /// Its own connection (it saves the walk).
    pub store: Store,
    pub coordinator: Arc<Coordinator>,
    pub leases: Arc<WorkerLeases>,
    pub to_pool: mpsc::Sender<Discovery>,
    /// The peer finder whose lookups the keys use.
    pub finder: SourceId,
    pub held: Arc<HeldSet>,
    pub filter: Arc<Handle>,
    pub opened: mpsc::Receiver<i64>,
    pub sightings: mpsc::Receiver<i64>,
    pub stats: Arc<VerifyStats>,
    /// [`window`] in production.
    pub window: usize,
    /// [`TICK`] in production.
    pub tick: Duration,
    /// [`REST_SECS`] in production.
    pub rest_secs: i64,
    pub now: fn() -> i64,
}

/// How a key was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Via {
    Opened,
    Sighting,
    Sweep,
}

/// What the feeder keeps between ticks.
struct State {
    store: Store,
    walk: Walk,
    /// [`Feed::window`], for the free places and the walk's share alike.
    window: usize,
    /// Opened ids, oldest first ([`Feed::opened`]).
    opened: mpsc::Receiver<i64>,
    /// Sighted ids taken off the queue and not examined yet, oldest first:
    /// at most [`SIGHTING_BUDGET`].
    carry: VecDeque<i64>,
    /// Keys in flight: their row, lease and how they were found.
    flight: HashMap<InfoHash, (i64, Token, Via)>,
    /// Sighted and opened ids queued lately, oldest first, with when: at most
    /// [`SIGHTINGS`]. The walk keeps its own place and doesn't read this.
    recent: VecDeque<(i64, i64)>,
    recent_at: HashMap<i64, i64>,
}

impl State {
    fn new(store: Store, walk: Walk, window: usize, opened: mpsc::Receiver<i64>) -> State {
        State {
            store,
            walk,
            window,
            opened,
            carry: VecDeque::new(),
            flight: HashMap::new(),
            recent: VecDeque::new(),
            recent_at: HashMap::new(),
        }
    }

    /// Tops the carried sightings up from the queue, to
    /// [`SIGHTING_BUDGET`] at most.
    fn refill(&mut self, queue: &mut mpsc::Receiver<i64>) {
        while self.carry.len() < SIGHTING_BUDGET {
            match queue.try_recv() {
                Ok(id) => self.carry.push_back(id),
                Err(_) => break,
            }
        }
    }

    /// Notes that sighted or opened row `id` was queued at `at`.
    fn remember(&mut self, id: i64, at: i64) {
        self.recent_at.insert(id, at);
        self.recent.push_back((id, at));
        while self.recent.len() > SIGHTINGS {
            if let Some((old, when)) = self.recent.pop_front()
                && self.recent_at.get(&old) == Some(&when)
            {
                self.recent_at.remove(&old);
            }
        }
    }

    /// Whether row `id` was queued as sighted or opened within [`SIGHTING_RETRY_SECS`].
    fn queued_lately(&self, id: i64, now: i64) -> bool {
        self.recent_at
            .get(&id)
            .is_some_and(|&at| now.saturating_sub(at) < SIGHTING_RETRY_SECS)
    }
}

/// Runs until aborted (the pipeline's stop aborts it, as the heartbeat).
pub(crate) async fn run(feed: Feed) {
    let Feed {
        store,
        coordinator,
        leases,
        to_pool,
        finder,
        held,
        filter,
        opened,
        mut sightings,
        stats,
        window,
        tick,
        rest_secs,
        now,
    } = feed;
    let walk: Walk = store.verify_walk().unwrap_or_default();
    let mut state = Some(State::new(store, walk, window, opened));
    let authority = coordinator.authority().clone();
    loop {
        // Leases that ended since the last tick.
        let st = state.as_mut().expect("held between ticks");
        let ended: Vec<(InfoHash, i64)> = st
            .flight
            .iter()
            .filter(|(k, (_, t, _))| authority.current(k, *t).is_none())
            .map(|(k, (id, _, _))| (*k, *id))
            .collect();
        for (k, _) in &ended {
            st.flight.remove(k);
        }
        let room = st.window.saturating_sub(st.flight.len());
        // A bounded share of the queue: the rest wait there, and it drops
        // and counts past [`SIGHTINGS`] (`queue_full`).
        st.refill(&mut sightings);
        let checked_at = authority.commit_seq();
        let at = now();
        let taken = state.take().expect("held between ticks");
        let (st, picked) = match tokio::task::spawn_blocking(move || {
            let mut st = taken;
            let picked = pick(&mut st, &ended, room, at, rest_secs);
            (st, picked)
        })
        .await
        {
            Ok(v) => v,
            // A panic in a store read: the feeder stops, as a failed task
            // does; the crawl goes on without it.
            Err(_) => return,
        };
        let mut st = st;
        let Picked {
            keys,
            upgraded,
            lost,
            cursor,
            max_id,
        } = picked;
        stats.upgraded.fetch_add(upgraded, Ordering::Relaxed);
        stats.lost_no_metadata.fetch_add(lost, Ordering::Relaxed);
        let engine = filter.current();
        for (id, wanted, via) in keys {
            // Held or on the floor under either of its hashes: never looked
            // up (§20.5.2).
            let hashes: Vec<[u8; 20]> = wanted.hashes().collect();
            if hashes.iter().any(|h| held.contains(h)) || engine.blocked_hash(&hashes).is_some() {
                continue;
            }
            let key = wanted.key;
            let lease = RestoredLease {
                cohort: crate::REFETCH_COHORT,
                source: finder,
                sources: 1u64 << finder.get(),
                strategy: strategy::REFETCH,
                discovered_at: at.div_euclid(3600) * 3600,
            };
            // Leased or in flight already (the crawl found it, or a commit
            // since the read): left to that.
            let Some(token) =
                authority.restore_if_free(WorkerId::LOCAL, key, lease, at, checked_at)
            else {
                continue;
            };
            leases.insert(key, token);
            st.flight.insert(key, (id, token, via));
            if via != Via::Sweep {
                st.remember(id, at);
            }
            match via {
                Via::Opened => &stats.queued_opened,
                Via::Sighting => &stats.queued_sighting,
                Via::Sweep => &stats.queued_sweep,
            }
            .fetch_add(1, Ordering::Relaxed);
            let d = Discovery {
                source: finder,
                found: Found::key(key, strategy::REFETCH),
                // The refetch cohort's hour, as a restored refetch has.
                at: crate::REFETCH_COHORT * 3600,
                reply: false,
            };
            if to_pool.send(d).await.is_err() {
                return;
            }
        }
        stats
            .in_flight
            .store(st.flight.len() as u64, Ordering::Relaxed);
        // After the tick's keys are leased, so a reader that sees the walk
        // past a row sees that row's key leased too, or never queued.
        stats.cursor.store(cursor.max(0) as u64, Ordering::Relaxed);
        // Only when the walk read: a tick that didn't keeps the last.
        if let Some(max_id) = max_id {
            stats.max_id.store(max_id.max(0) as u64, Ordering::Relaxed);
        }
        state = Some(st);
        tokio::time::sleep(tick).await;
    }
}

/// One tick's store work.
struct Picked {
    keys: Vec<(i64, Wanted, Via)>,
    upgraded: u64,
    lost: u64,
    cursor: i64,
    /// The highest stored id, when the walk read this tick.
    max_id: Option<i64>,
}

/// Reads, on the feeder's own connection: how each ended lease's row
/// stands, then up to `room` wanted keys: the walk's up to its own share
/// ([`WALK_SHARE`]), the opened ones, the carried sightings, then the walk's
/// again. Opened and sighted ids are examined until there's no room left.
/// A store error ends the tick with what it has; the next tick tries again.
fn pick(
    st: &mut State,
    ended: &[(InfoHash, i64)],
    room: usize,
    now: i64,
    rest_secs: i64,
) -> Picked {
    let mut out = Picked {
        keys: Vec::new(),
        upgraded: 0,
        lost: 0,
        cursor: st.walk.cursor,
        max_id: None,
    };
    let rest_secs = rest_secs.max(1);
    // Upgraded only when the row reads verified now; one deleted, held or
    // made private since is neither upgraded nor lost.
    for (_, id) in ended {
        match st.store.is_wanted(*id) {
            Ok(Some(_)) => out.lost += 1,
            Ok(None) => {
                if st.store.import_quality(*id).is_ok_and(|q| {
                    q.is_some_and(|q| {
                        q.verification == lodestar_store::import::Verification::Verified
                    })
                }) {
                    out.upgraded += 1;
                }
            }
            Err(_) => {}
        }
    }
    let in_flight: HashSet<i64> = st.flight.values().map(|(id, _, _)| *id).collect();
    let mut taken: HashSet<i64> = HashSet::new();
    let walked = (st.flight.values())
        .filter(|(_, _, via)| *via == Via::Sweep)
        .count();
    let share = st.window.div_ceil(WALK_SHARE).saturating_sub(walked);
    let mut windows = 0;
    let mut sweep = |st: &mut State, out: &mut Picked, taken: &mut HashSet<i64>, upto: usize| {
        walk_on(
            st,
            out,
            taken,
            &in_flight,
            &mut windows,
            upto,
            now,
            rest_secs,
        );
    };
    sweep(st, &mut out, &mut taken, share.min(room));
    while out.keys.len() < room {
        let (id, via) = match st.opened.try_recv() {
            Ok(id) => (id, Via::Opened),
            Err(_) => match st.carry.pop_front() {
                Some(id) => (id, Via::Sighting),
                None => break,
            },
        };
        if in_flight.contains(&id) || st.queued_lately(id, now) || !taken.insert(id) {
            continue;
        }
        if let Ok(Some(w)) = st.store.is_wanted(id) {
            out.keys.push((id, w, via));
        }
    }
    sweep(st, &mut out, &mut taken, room);
    // Saved below the walk's keys still in flight, this tick's included:
    // a restart drops them from the saved queue, so it reads them again
    // rather than leaving them to the next pass. A sighted key can be
    // anywhere in the table, so it never moves the saved place back.
    let flying = st
        .flight
        .values()
        .filter(|(_, _, via)| *via == Via::Sweep)
        .map(|(id, _, _)| *id)
        .chain(
            out.keys
                .iter()
                .filter(|(_, _, via)| *via == Via::Sweep)
                .map(|(id, _, _)| *id),
        )
        .min();
    let saved = Walk {
        cursor: flying.map_or(st.walk.cursor, |id| st.walk.cursor.min(id - 1)),
        ..st.walk
    };
    let _ = st.store.set_verify_walk(saved);
    out.cursor = st.walk.cursor;
    out
}

/// The walk's part of [`pick`]: reads on from its place until `out` holds
/// `upto` keys, at most [`WINDOWS_PER_TICK`] `windows` a tick.
#[allow(clippy::too_many_arguments)]
fn walk_on(
    st: &mut State,
    out: &mut Picked,
    taken: &mut HashSet<i64>,
    in_flight: &HashSet<i64>,
    windows: &mut usize,
    upto: usize,
    now: i64,
    rest_secs: i64,
) {
    while out.keys.len() < upto && *windows < WINDOWS_PER_TICK {
        let batch = match st.store.wanted_between(st.walk.cursor, SPAN) {
            Ok(b) => b,
            Err(_) => break,
        };
        out.max_id = Some(batch.max_id);
        if st.walk.cursor >= batch.max_id {
            // Read up to the highest id: rest, then start over.
            if st.walk.rest_until == 0 {
                st.walk.rest_until = now.saturating_add(rest_secs);
            } else if now >= st.walk.rest_until {
                st.walk = Walk {
                    cursor: 0,
                    pass_started: now,
                    rest_until: 0,
                };
            } else {
                break;
            }
            continue;
        }
        *windows += 1;
        if st.walk.pass_started == 0 {
            st.walk.pass_started = now;
        }
        // The walk goes on after the last row it takes: a window with
        // more wanted rows than there's room for is read again from there.
        let mut next = batch.next;
        for (id, w) in batch.rows {
            if out.keys.len() >= upto {
                next = id - 1;
                break;
            }
            if in_flight.contains(&id) || !taken.insert(id) {
                continue;
            }
            out.keys.push((id, w, Via::Sweep));
        }
        st.walk.cursor = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_bencode::{OwnedValue, to_vec};
    use lodestar_metainfo::Info;
    use lodestar_store::{NewTorrent, PreparedTorrent, StoreConfig, WriteBatch, flags};

    const T: i64 = 1_700_000_000;

    fn raw(n: u32) -> Vec<u8> {
        let b = |s: &[u8]| OwnedValue::Bytes(s.to_vec());
        to_vec(&OwnedValue::Dict(
            [
                (b"length".to_vec(), OwnedValue::Int(5)),
                (b"name".to_vec(), b(format!("Import {n}").as_bytes())),
                (b"piece length".to_vec(), OwnedValue::Int(16_384)),
                (b"pieces".to_vec(), b(&[0; 20])),
            ]
            .into_iter()
            .collect(),
        ))
    }

    /// Stores `n` legacy imports (unverified); their ids.
    fn imports(store: &mut Store, from: u32, n: u32) -> Vec<i64> {
        let src = store.register_source("bitmagnet", "1", T).unwrap();
        (from..from + n)
            .map(|i| {
                let mut info = Info::parse(&raw(i)).unwrap();
                info.info_size = 0;
                store
                    .insert(&[NewTorrent {
                        info: &info,
                        raw_info: None,
                        discovered_at: T,
                        metadata_at: T,
                        extra_flags: flags::IMPORTED,
                        source: src,
                    }])
                    .unwrap()[0]
                    .id()
            })
            .collect()
    }

    /// Delivers import `n`'s verified dict, as a local fetch does.
    fn verify(store: &mut Store, n: u32) {
        let r = raw(n);
        let p = store
            .preparer()
            .prepare(&Info::parse(&r).unwrap(), Some(&r))
            .unwrap();
        store
            .write(&WriteBatch {
                prepared: &[PreparedTorrent {
                    torrent: &p,
                    discovered_at: T,
                    metadata_at: T,
                    extra_flags: 0,
                    source: SourceId::new(0).unwrap(),
                    verified: true,
                }],
                ..WriteBatch::default()
            })
            .unwrap();
    }

    fn state(store: Store) -> State {
        let walk = store.verify_walk().unwrap();
        // No share of its own, unless a test gives it one. The opened
        // queue is closed: a test that opens one brings its own.
        State::new(store, walk, 0, mpsc::channel(1).1)
    }

    fn ids(p: &Picked) -> Vec<i64> {
        p.keys.iter().map(|k| k.0).collect()
    }

    #[test]
    fn the_refetch_strategy_is_the_pools_wanted_and_a_local_only_lease() {
        assert_eq!(strategy::REFETCH, lodestar_sources::pool::WANTED);
        // A key is wanted only in the refetch cohort: a plugin's own 200
        // from a real hour isn't.
        assert_eq!(crate::REFETCH_COHORT, lodestar_sources::pool::WANTED_COHORT);
        let lease = lodestar_cluster::Lease {
            holder: WorkerId::LOCAL,
            token: Token(1),
            cohort: crate::REFETCH_COHORT,
            source: SourceId::new(0).unwrap(),
            sources: 1,
            strategy: strategy::REFETCH,
            discovered_at: T,
            finder: None,
        };
        assert!(lease.local_only(), "never leased to a remote worker");
        assert!(
            !lodestar_cluster::Lease {
                strategy: strategy::SAMPLE,
                ..lease
            }
            .local_only()
        );
        assert!(
            !lodestar_cluster::Lease {
                cohort: T / 3600,
                ..lease
            }
            .local_only()
        );
    }

    /// The runner's condition on the channel: the writer's offer never
    /// waits, however full the queue is; what it can't queue is counted.
    #[tokio::test]
    async fn a_full_queue_never_blocks_the_writers_offer() {
        let stats = Arc::new(VerifyStats::default());
        let (tx, _rx) = sightings(stats.clone());
        let offered = tokio::time::timeout(Duration::from_secs(10), async {
            for id in 0..(SIGHTINGS as i64 + 500) {
                tx.offer(id);
            }
        })
        .await;
        assert!(offered.is_ok(), "an offer waited");
        assert_eq!(stats.lost_queue_full.load(Ordering::Relaxed), 500);
    }

    #[test]
    fn the_walk_takes_only_what_there_is_room_for_and_goes_on_from_there() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let all = imports(&mut store, 0, 6);
        verify(&mut store, 1);
        let mut st = state(store);
        let p = pick(&mut st, &[], 3, T, REST_SECS);
        assert_eq!(
            ids(&p),
            [all[0], all[2], all[3]],
            "the verified one skipped"
        );
        assert_eq!(st.walk.cursor, all[3], "it stops after the last taken");
        assert_eq!(st.walk.pass_started, T);
        let p = pick(&mut st, &[], 3, T, REST_SECS);
        assert_eq!(ids(&p), [all[4], all[5]]);
        // Saved below this tick's keys, which are in flight now: a restart
        // drops them from the saved queue, so it reads them again.
        assert_eq!(
            st.store.verify_walk().unwrap(),
            Walk {
                cursor: all[4] - 1,
                ..st.walk
            }
        );
        // Once they're done, the saved place is the walk's own.
        let p = pick(&mut st, &[], 3, T, REST_SECS);
        assert!(p.keys.is_empty());
        assert_eq!(st.store.verify_walk().unwrap(), st.walk);
    }

    #[test]
    fn a_finished_pass_rests_but_reads_new_rows_then_starts_over() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let first = imports(&mut store, 0, 2);
        let mut st = state(store);
        // Read up to the highest id: it rests from then.
        assert_eq!(ids(&pick(&mut st, &[], 10, T, REST_SECS)), first);
        assert_eq!(st.walk.rest_until, T + REST_SECS);
        assert!(pick(&mut st, &[], 10, T + 1, REST_SECS).keys.is_empty());
        // A row imported during the rest is read as it comes.
        let later = imports(&mut st.store, 10, 1);
        assert_eq!(ids(&pick(&mut st, &[], 10, T + 2, REST_SECS)), later);
        assert!(pick(&mut st, &[], 10, T + 3, REST_SECS).keys.is_empty());
        // Once the rest is over, every row still wanted gets another try.
        let after = T + REST_SECS;
        let p = pick(&mut st, &[], 10, after, REST_SECS);
        assert_eq!(ids(&p), [first[0], first[1], later[0]]);
        // Read through again in the same call: resting from then.
        assert_eq!(
            (st.walk.pass_started, st.walk.rest_until),
            (after, after + REST_SECS)
        );
    }

    #[test]
    fn sightings_go_first_and_a_sighted_row_waits_a_day_to_go_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let all = imports(&mut store, 0, 4);
        verify(&mut store, 3);
        let mut st = state(store);
        // Sighted: the last two, one twice; the verified one isn't wanted.
        st.carry.extend([all[2], all[3], all[2]]);
        let p = pick(&mut st, &[], 2, T, REST_SECS);
        assert_eq!(
            p.keys.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(),
            [(all[2], Via::Sighting), (all[0], Via::Sweep)]
        );
        st.remember(all[2], T);
        st.carry.push_back(all[2]);
        let p = pick(&mut st, &[], 1, T + 60, REST_SECS);
        assert_ne!(ids(&p), [all[2]], "queued a minute ago");
        st.carry.push_back(all[2]);
        let p = pick(&mut st, &[], 1, T + SIGHTING_RETRY_SECS, REST_SECS);
        assert_eq!(ids(&p), [all[2]], "a day on, it may go again");
    }

    /// X-verify-feed-share: with more sightings than there's room for, tick
    /// after tick, the walk still has its share in flight and gets to the
    /// end; with none waiting, sightings take the places it leaves.
    #[test]
    fn the_walk_moves_on_however_many_are_sighted() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let walked = imports(&mut store, 0, 12);
        let sighted = imports(&mut store, 100, 100);
        let mut st = state(store);
        st.window = 8;
        st.carry.extend(&sighted);
        let mut seen = Vec::new();
        for tick in 0..6 {
            // Everything in flight ends between two ticks, or only what was
            // sighted: the walk's share counts what it still has out.
            let all = tick % 2 == 0;
            st.flight
                .retain(|_, (_, _, via)| !all && *via == Via::Sweep);
            let out = st.flight.len();
            let p = pick(&mut st, &[], 8 - out, T, REST_SECS);
            assert_eq!(p.keys.len(), 8 - out, "no place is left empty");
            for (id, w, via) in p.keys {
                st.flight.insert(w.key, (id, Token(1), via));
                if via == Via::Sweep {
                    seen.push(id);
                }
            }
            let sweeps = st.flight.values().filter(|f| f.2 == Via::Sweep).count();
            assert_eq!(sweeps, 2, "one place in four");
        }
        assert_eq!(seen, walked[..6]);
        // At rest it leaves its places to the sightings.
        st.flight.clear();
        st.walk.cursor = *sighted.last().unwrap();
        let p = pick(&mut st, &[], 8, T, REST_SECS);
        assert!(p.keys.iter().all(|k| k.2 == Via::Sighting));
        assert_eq!(p.keys.len(), 8);
    }

    /// X-verify-opened-first: an opened row goes before a sighted one and
    /// the walk's, but for the walk's own share, and once a day however
    /// often it's opened; one that wants nothing is passed over.
    #[test]
    fn an_opened_row_goes_first_and_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let all = imports(&mut store, 0, 6);
        verify(&mut store, 5);
        let mut st = state(store);
        let (opened, rx) = opened();
        st.opened = rx;
        for id in [all[5], all[4], all[4]] {
            opened.ask(id);
        }
        st.carry.push_back(all[3]);
        st.window = 4;
        let p = pick(&mut st, &[], 4, T, REST_SECS);
        assert_eq!(
            p.keys.iter().map(|k| (k.0, k.2)).collect::<Vec<_>>(),
            [
                (all[0], Via::Sweep),
                (all[4], Via::Opened),
                (all[3], Via::Sighting),
                (all[1], Via::Sweep),
            ]
        );
        st.window = 0;
        st.remember(all[4], T);
        opened.ask(all[4]);
        let p = pick(&mut st, &[], 1, T + 60, REST_SECS);
        assert_ne!(ids(&p), [all[4]], "asked for a minute ago");
        // Without room it waits, and a day on it may go again.
        opened.ask(all[4]);
        let later = T + SIGHTING_RETRY_SECS;
        assert!(pick(&mut st, &[], 0, later, REST_SECS).keys.is_empty());
        assert_eq!(ids(&pick(&mut st, &[], 1, later, REST_SECS)), [all[4]]);
    }

    /// Opening torrents never waits for the feeder, and [`OPENED`] ids wait
    /// at most: past that one is dropped.
    #[test]
    fn the_opened_queue_is_bounded_and_never_blocks() {
        let (opened, mut rx) = opened();
        (0..2 * OPENED as i64).for_each(|id| opened.ask(id));
        let waiting: Vec<i64> = std::iter::from_fn(|| rx.try_recv().ok()).collect();
        assert!(waiting.into_iter().eq(0..OPENED as i64));
    }

    /// The runner's review: a queue of mostly unwanted sightings is worked
    /// through a bounded share a tick, so a wanted one behind them is
    /// queued within a bounded number of ticks; examining stops once
    /// there's no room, and what's left waits for the next tick.
    #[test]
    fn a_wanted_sighting_behind_many_unwanted_ones_goes_within_bounded_ticks() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let wanted = imports(&mut store, 0, 1)[0];
        let mut st = state(store);
        // The walk is resting, so only the sightings can find it.
        st.walk = Walk {
            cursor: wanted,
            pass_started: T,
            rest_until: T + REST_SECS,
        };
        let stats = Arc::new(VerifyStats::default());
        let (tx, mut rx) = sightings(stats.clone());
        // Rows that aren't stored are as unwanted as verified ones.
        let unwanted = 2 * SIGHTING_BUDGET + 1;
        for n in 0..unwanted {
            tx.offer(1_000_000 + n as i64);
        }
        tx.offer(wanted);
        let mut ticks = 0;
        let found = loop {
            ticks += 1;
            st.refill(&mut rx);
            assert!(st.carry.len() <= SIGHTING_BUDGET);
            let p = pick(&mut st, &[], 1, T, REST_SECS);
            if !p.keys.is_empty() {
                break ids(&p);
            }
            assert!(ticks < 10, "not queued");
        };
        assert_eq!(found, [wanted]);
        assert_eq!(ticks, unwanted.div_ceil(SIGHTING_BUDGET));
        assert_eq!(stats.lost_queue_full.load(Ordering::Relaxed), 0);
        // With room for one, examining stops at the first wanted id: the
        // ids behind it wait, unexamined, for the next tick.
        tx.offer(wanted);
        for n in 0..5 {
            tx.offer(2_000_000 + n);
        }
        st.refill(&mut rx);
        let p = pick(&mut st, &[], 1, T + SIGHTING_RETRY_SECS, REST_SECS);
        assert_eq!(ids(&p), [wanted]);
        assert_eq!(st.carry.len(), 5);
    }

    #[test]
    fn an_ended_lease_counts_as_upgraded_or_lost() {
        let dir = tempfile::tempdir().unwrap();
        let mut store = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
        let all = imports(&mut store, 0, 2);
        verify(&mut store, 0);
        let mut st = state(store);
        let k = InfoHash([0; 20]);
        // Verified, still wanted, and gone (deleted since): only the first
        // is an upgrade, and a row that's gone is neither.
        let p = pick(
            &mut st,
            &[(k, all[0]), (k, all[1]), (k, 9_999)],
            0,
            T,
            REST_SECS,
        );
        assert_eq!((p.upgraded, p.lost), (1, 1));
    }
}
