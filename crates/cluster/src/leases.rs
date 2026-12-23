//! Fleet-wide in-flight leases with fencing tokens (architecture §19.3).
//!
//! Every new key is fetched by exactly one worker: the coordinator grants
//! it to the first worker that claims it, and later claims for the same
//! key only add their source to the lease. "Harvested" is counted at grant
//! time, once per key across the fleet, which keeps "new to us" globally
//! true.
//!
//! A lease ends exactly once:
//! - the holder commits the torrent or reports it lost, with the lease's
//!   token;
//! - the holder goes silent for longer than the TTL, and the lease expires
//!   (to be granted again elsewhere with its cohort and sources kept); or
//! - the holder reported its result `Fetched` (its batch was accepted) and
//!   no commit came within a TTL of that, holder alive or not: it expires
//!   the same way (X-wk-fetched-lease).
//!
//! A report carrying any other token is stale (from a holder whose lease
//! expired) and changes nothing, so nothing is ever counted twice.
//!
//! [`LeaseTable`] is the bare table. [`LeaseAuthority`] is the one instance
//! the coordinator runs (WK-0): the table, the queue of keys waiting to be
//! granted again, and the [`LeaseEvents`] hook that does the funnel
//! accounting. The pipeline holds it and calls it directly for its built-in
//! worker; the cluster server gets an `Arc` to the same authority only when
//! remote workers are allowed, so a key can never be leased twice (once
//! locally, once remotely).

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use lodestar_metainfo::InfoHash;
use lodestar_store::SourceId;

/// A worker in the fleet. [`WorkerId::LOCAL`] is the coordinator's
/// built-in worker.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct WorkerId(pub u32);

impl WorkerId {
    pub const LOCAL: WorkerId = WorkerId(0);
}

/// A fencing token. The high 32 bits are the coordinator's epoch (its
/// start time), so a token issued before a restart never equals one
/// issued after it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Token(pub u64);

/// The strategy of a key only the built-in worker fetches: an import's
/// verified dict the verify feeder wants (the pipeline's
/// `strategy::REFETCH`, the pool's `WANTED`). A remote worker's record
/// can't upgrade a complete import (WK-9), so such a key is never granted
/// to one: a remote claim gets [`Claimed::Held`], and a re-grant never
/// picks a remote target (X-import-verify-refetch). Read from
/// [`Lease::strategy`] and [`Lease::cohort`] ([`LOCAL_ONLY_COHORT`]), so
/// nothing more is stored.
pub const LOCAL_ONLY_STRATEGY: u8 = 200;

/// The cohort a local-only lease carries with [`LOCAL_ONLY_STRATEGY`]: the
/// pipeline's `REFETCH_COHORT`, an hour no discovery has. A plugin's own
/// strategy 200 from a real discovery hour is an ordinary lease.
pub const LOCAL_ONLY_COHORT: i64 = i64::MAX / 3600;

impl Lease {
    /// Whether only the built-in worker may hold it
    /// ([`LOCAL_ONLY_STRATEGY`]).
    pub fn local_only(&self) -> bool {
        self.strategy == LOCAL_ONLY_STRATEGY && self.cohort == LOCAL_ONLY_COHORT
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Lease {
    pub holder: WorkerId,
    pub token: Token,
    /// Discovery hour, for cohort attribution (§7).
    pub cohort: i64,
    /// The source that found it first.
    pub source: SourceId,
    /// Every source that reported it while it was leased (a bitset).
    pub sources: u64,
    pub strategy: u8,
    /// Unix seconds of the first discovery.
    pub discovered_at: i64,
    /// The worker the key was first granted to, while no other worker
    /// has claimed it: cleared, under the authority's lock, the first time
    /// another does (held, or waiting for a re-grant), and `None` for a
    /// lease restored from an earlier run. Kept across re-grants. Insights'
    /// marginal gain (WK-15) counts a lease that ends with it set.
    pub finder: Option<WorkerId>,
}

/// What a claim got.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Claimed {
    /// The claimer holds the key now. The caller counts it as harvested.
    Granted(Token),
    /// Already leased (possibly to the claimer itself). The claim's
    /// source was added to the lease; its peer hints belong to `holder`.
    Held { holder: WorkerId, token: Token },
}

/// A key as a worker found it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Claim {
    pub key: InfoHash,
    pub source: SourceId,
    pub strategy: u8,
    /// Unix seconds.
    pub at: i64,
}

#[derive(Debug)]
pub struct LeaseTable {
    epoch: u32,
    seq: u32,
    /// Seconds a worker may stay silent before its leases expire.
    ttl: i64,
    leases: HashMap<InfoHash, Lease>,
    /// Unix seconds each worker was last heard from.
    workers: HashMap<WorkerId, i64>,
    /// Leases whose results the holder's batch delivered (`Fetched`, sent
    /// on the coordinator's `Accepted`): token → key, and when it was
    /// marked (X-wk-fetched-lease). Only the commit, a loss, an eviction or
    /// the TTL after the mark ends one; meanwhile the holder's own claims
    /// are answered as committed, never with the lease.
    fetched: HashMap<Token, (InfoHash, i64)>,
    /// The session each lease was last handed to its holder on (WK-11b):
    /// a grant, a re-grant, or the holder's own claim answered with it.
    /// [`PINNED`] for a late result's lease, which the coordinator holds
    /// for a result already in hand. Ends with the lease.
    delivered: HashMap<Token, u64>,
    /// The keys each worker holds, kept with `leases` on every insert and
    /// removal: a count is one lookup (the per-worker cap, CLUSTER-02), and
    /// an eviction, expiry or reconcile visits only that worker's leases,
    /// not the whole table (X-worker-839-followups). A worker with none has
    /// no entry.
    by_worker: HashMap<WorkerId, HashSet<InfoHash>>,
    /// Per key, the leases that ended without an outcome while marked
    /// fetched: their holder's batch was accepted while the token was
    /// current, so its commit may still come (X-cluster-funnel-commit). At
    /// most [`ACCEPTED_HOPS`] each, the newest kept, and at most
    /// [`ACCEPTED_KEYS`] keys. Gone once the key reaches a terminal state
    /// (but a re-grant's store check finding it stored, which that commit
    /// counts), or is granted afresh.
    accepted: HashMap<InfoHash, Vec<Lease>>,
    /// What the saved fetch queue still says of leases that have ended.
    saved: SavedLeases,
}

/// Remote leases that ended while the saved fetch queue still names their
/// holder and token (§19.3, §19.8). A start gives a saved lease back to its
/// holder, so a key here goes to no other remote worker until its saved
/// row is updated: once another remote worker holds a key, no earlier token
/// of it becomes current again, whenever the coordinator stops.
///
/// Two leases are made without waiting: the built-in worker's, and one for
/// a late result already in hand ([`LeaseAuthority::restore_if_free`]). No
/// remote worker is told of the second while its key is here: a claim for
/// it, its holder's included, is answered as busy.
///
/// A lease granted since the last save isn't in the saved rows, which its
/// token shows ([`up_to`](Self::up_to)), so it isn't remembered. Each
/// completed save clears what ended before it.
#[derive(Debug, Default)]
struct SavedLeases {
    /// Off until the pipeline follows it ([`LeaseAuthority::follow_saves`]):
    /// nothing is saved, so nothing is remembered.
    on: bool,
    /// The last token issued when the rows were last read for a save.
    /// Every remote lease with a token up to this may be in the saved rows.
    up_to: u64,
    /// A save is between reading its rows and its commit. No update is
    /// started meanwhile: the save would write the old row back.
    saving: bool,
    /// Leases that ended since the rows were last read, by key: the token
    /// saved, and whether the key is in `todo` or being updated.
    ended: HashMap<InfoHash, (Token, bool)>,
    /// The same, ended before the running save read its rows: the save
    /// replaces them.
    before: HashMap<InfoHash, (Token, bool)>,
    /// Keys whose row is to be updated now, oldest first. May name keys no
    /// longer in `ended`; they're skipped.
    todo: VecDeque<InfoHash>,
}

/// Ended leases remembered, past which no key goes to a remote worker
/// until a save or updates of their rows bring them down again. A store
/// that can't write its queue would otherwise add a fleet's leases to them
/// every interval.
pub const SAVED_FULL: usize = 4 * SAVED_IDLE;

/// Ended leases [`SavedLeases`] keeps until their key is claimed again or
/// the next save replaces their rows; past it, their rows are updated at
/// once, so the memory stays small.
pub const SAVED_IDLE: usize = 65_536;

impl SavedLeases {
    fn ended(&mut self, key: InfoHash, token: Token) {
        if !self.on || token.0 > self.up_to {
            return;
        }
        let now = self.ended.len() >= SAVED_IDLE;
        self.ended.insert(key, (token, now));
        if now {
            self.todo.push_back(key);
        }
    }

    /// Whether `key` waits for its saved row.
    fn holds_back(&self, key: &InfoHash) -> bool {
        self.ended.len() + self.before.len() >= SAVED_FULL || self.names(key)
    }

    /// Whether `key`'s saved row may name a lease that has ended.
    fn names(&self, key: &InfoHash) -> bool {
        self.ended.contains_key(key) || self.before.contains_key(key)
    }

    /// `key` is wanted: its row is updated next.
    fn want(&mut self, key: &InfoHash) {
        if let Some((_, queued)) = self.ended.get_mut(key)
            && !*queued
        {
            *queued = true;
            self.todo.push_back(*key);
        }
    }

    /// A save reads its rows now.
    fn begin(&mut self, last: Token) {
        self.up_to = last.0;
        self.saving = true;
        self.before.extend(self.ended.drain());
        self.todo.clear();
    }

    /// The save ended: `saved`, or with the rows as they were.
    fn end(&mut self, saved: bool) {
        self.saving = false;
        let before = std::mem::take(&mut self.before);
        if saved {
            return;
        }
        for (key, (token, _)) in before {
            self.ended.entry(key).or_insert_with(|| {
                self.todo.push_back(key);
                (token, true)
            });
        }
    }

    /// The next rows to update, at most `max`.
    fn take(&mut self, max: usize) -> Vec<(InfoHash, Token)> {
        let mut out = Vec::new();
        while !self.saving && out.len() < max {
            let Some(key) = self.todo.pop_front() else {
                break;
            };
            if let Some(&(token, _)) = self.ended.get(&key) {
                out.push((key, token));
            }
        }
        out
    }

    /// The rows [`take`](Self::take) gave were updated, or weren't: then
    /// they're updated next time.
    fn updated(&mut self, rows: &[(InfoHash, Token)], ok: bool) {
        for (key, token) in rows {
            let same =
                |m: &HashMap<InfoHash, (Token, bool)>| m.get(key).is_some_and(|e| e.0 == *token);
            if ok {
                if same(&self.ended) {
                    self.ended.remove(key);
                }
                if same(&self.before) {
                    self.before.remove(key);
                }
            } else if same(&self.ended) {
                self.todo.push_back(*key);
            }
        }
    }
}

/// The leases [`LeaseTable`] remembers per key as ended with accepted
/// results: a key expired and re-granted more often than this has its
/// oldest forgotten (its commit then counts as late, as before).
pub const ACCEPTED_HOPS: usize = 4;

/// Keys [`LeaseTable`] remembers leases of at most: past it, a lease that
/// ends with accepted results isn't remembered, and its commit counts as
/// late, as before.
pub const ACCEPTED_KEYS: usize = 65_536;

/// [`LeaseTable`]'s delivery mark for a lease the coordinator holds on a
/// worker's behalf for a result already in hand (a late result, plan Q7):
/// never returned by a reconcile.
const PINNED: u64 = u64::MAX;

impl LeaseTable {
    pub fn new(epoch: u32, ttl_secs: i64) -> LeaseTable {
        LeaseTable {
            epoch,
            seq: 0,
            ttl: ttl_secs,
            leases: HashMap::new(),
            workers: HashMap::new(),
            fetched: HashMap::new(),
            delivered: HashMap::new(),
            by_worker: HashMap::new(),
            accepted: HashMap::new(),
            saved: SavedLeases::default(),
        }
    }

    /// Adds a lease; `key` must have none.
    fn put(&mut self, key: InfoHash, lease: Lease) {
        self.by_worker.entry(lease.holder).or_default().insert(key);
        let old = self.leases.insert(key, lease);
        debug_assert!(old.is_none(), "a key leased twice");
    }

    /// Removes `key`'s lease, if any, keeping the counts.
    fn take(&mut self, key: &InfoHash) -> Option<Lease> {
        let lease = self.leases.remove(key)?;
        if let Some(keys) = self.by_worker.get_mut(&lease.holder) {
            keys.remove(key);
            if keys.is_empty() {
                self.by_worker.remove(&lease.holder);
            }
        }
        if lease.holder != WorkerId::LOCAL {
            self.saved.ended(*key, lease.token);
        }
        Some(lease)
    }

    /// The last token issued: every live lease's is at most this.
    fn last_token(&self) -> Token {
        Token((u64::from(self.epoch) << 32) | u64::from(self.seq))
    }

    /// Forgets the per-token marks of a lease that ended.
    fn ended(&mut self, token: Token) {
        self.fetched.remove(&token);
        self.delivered.remove(&token);
    }

    /// Ends the leases of `keys` (those still leased), with their marks.
    /// None of them has an outcome: one marked fetched is remembered as
    /// ended with accepted results ([`LeaseTable::accepted`]).
    fn end_all(&mut self, keys: Vec<InfoHash>) -> Vec<(InfoHash, Lease)> {
        let mut out = Vec::with_capacity(keys.len());
        for k in keys {
            if let Some(l) = self.take(&k) {
                if self.fetched.contains_key(&l.token)
                    && (self.accepted.len() < ACCEPTED_KEYS || self.accepted.contains_key(&k))
                {
                    let ended = self.accepted.entry(k).or_default();
                    if ended.len() >= ACCEPTED_HOPS {
                        ended.remove(0);
                    }
                    ended.push(l);
                }
                self.ended(l.token);
                out.push((k, l));
            }
        }
        out
    }

    /// `key`'s lease that `worker` held under `token`, if it ended with
    /// accepted results.
    fn ended_accepted(&self, key: &InfoHash, token: Token, worker: WorkerId) -> Option<Lease> {
        self.accepted
            .get(key)?
            .iter()
            .find(|l| l.token == token && l.holder == worker)
            .copied()
    }

    /// The key reached a terminal state, or was granted afresh: no lease
    /// of it ended with accepted results any more.
    fn forget_accepted(&mut self, key: &InfoHash) {
        self.accepted.remove(key);
    }

    fn token(&mut self) -> Token {
        // 4 billion grants in one run would wrap; restart a new epoch
        // instead of ever reusing a token.
        self.seq = self.seq.checked_add(1).unwrap_or_else(|| {
            self.epoch = self.epoch.wrapping_add(1);
            1
        });
        Token((u64::from(self.epoch) << 32) | u64::from(self.seq))
    }

    /// Records that `worker` is alive, renewing all its leases at once.
    pub fn heartbeat(&mut self, worker: WorkerId, now: i64) {
        self.workers.insert(worker, now);
    }

    /// Claims a newly found key for `worker`. A claim is also a sign of
    /// life.
    pub fn claim(&mut self, worker: WorkerId, c: Claim, now: i64) -> Claimed {
        self.heartbeat(worker, now);
        let bit = 1u64 << c.source.get();
        if let Some(lease) = self.leases.get_mut(&c.key) {
            lease.sources |= bit;
            if lease.finder != Some(worker) {
                lease.finder = None;
            }
            return Claimed::Held {
                holder: lease.holder,
                token: lease.token,
            };
        }
        let token = self.token();
        // A fresh harvest: whatever ended before it is another item's.
        self.forget_accepted(&c.key);
        self.put(
            c.key,
            Lease {
                holder: worker,
                token,
                cohort: c.at.div_euclid(3600),
                source: c.source,
                sources: bit,
                strategy: c.strategy,
                discovered_at: c.at,
                finder: Some(worker),
            },
        );
        Claimed::Granted(token)
    }

    /// Re-establishes a lease that outlived a coordinator restart (a key
    /// saved in the fetch queue). It was counted as harvested in its own
    /// run, so this isn't a grant. A key that's already leased keeps its
    /// lease.
    pub fn restore(
        &mut self,
        worker: WorkerId,
        key: InfoHash,
        lease: RestoredLease,
        now: i64,
    ) -> Token {
        self.heartbeat(worker, now);
        if let Some(l) = self.leases.get(&key) {
            return l.token;
        }
        let token = self.token();
        self.put(
            key,
            Lease {
                holder: worker,
                token,
                cohort: lease.cohort,
                source: lease.source,
                sources: lease.sources,
                strategy: lease.strategy,
                discovered_at: lease.discovered_at,
                finder: None,
            },
        );
        token
    }

    /// Re-establishes a remote worker's lease that outlived a coordinator
    /// restart under its own `token` (X-cluster-reconcile-keys), so the
    /// worker's reconcile finds it held and nobody else fetches the key.
    /// Only before this table has issued a token: tokens issued afterwards
    /// come from an epoch above every token restored this way, so none is
    /// ever issued twice. `false` and nothing changed if the key is
    /// leased, a token was issued already, `token` is in an epoch no
    /// later one can follow, or `worker` is the built-in worker.
    pub fn restore_held(
        &mut self,
        worker: WorkerId,
        key: InfoHash,
        token: Token,
        lease: RestoredLease,
        now: i64,
    ) -> bool {
        let epoch = (token.0 >> 32) as u32;
        if worker == WorkerId::LOCAL
            || self.seq != 0
            || self.leases.contains_key(&key)
            || epoch == u32::MAX
        {
            return false;
        }
        // Every token issued from here on is from a later epoch than any
        // restored, whatever this run's start time says (a store restored
        // from a copy may carry tokens from a later epoch than now).
        if epoch >= self.epoch {
            self.epoch = epoch + 1;
        }
        self.heartbeat(worker, now);
        self.put(
            key,
            Lease {
                holder: worker,
                token,
                cohort: lease.cohort,
                source: lease.source,
                sources: lease.sources,
                strategy: lease.strategy,
                discovered_at: lease.discovered_at,
                finder: None,
            },
        );
        true
    }

    /// The epoch the next token is issued in.
    pub fn epoch(&self) -> u32 {
        self.epoch
    }

    /// Whether `token` is the key's current lease.
    pub fn is_current(&self, key: &InfoHash, token: Token) -> bool {
        self.leases.get(key).is_some_and(|l| l.token == token)
    }

    pub fn get(&self, key: &InfoHash) -> Option<&Lease> {
        self.leases.get(key)
    }

    /// Ends a lease: its key was committed or lost. A stale token (from a
    /// lease that already ended) returns `None` and changes nothing.
    pub fn release(&mut self, key: &InfoHash, token: Token) -> Option<Lease> {
        if !self.is_current(key, token) {
            return None;
        }
        self.ended(token);
        self.take(key)
    }

    /// The holder's batch carrying `key`'s result was accepted: marked
    /// fetched, from the first mark (a repeat keeps it). `None`, nothing
    /// marked, unless `worker` holds the key under `token`.
    pub fn mark_fetched(
        &mut self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        now: i64,
    ) -> Option<Lease> {
        let lease = *self
            .leases
            .get(key)
            .filter(|l| l.holder == worker && l.token == token)?;
        self.fetched.entry(token).or_insert((*key, now));
        Some(lease)
    }

    /// Whether `worker` holds `key` under a lease marked fetched.
    pub fn is_fetched(&self, worker: WorkerId, key: &InfoHash) -> bool {
        self.leases
            .get(key)
            .is_some_and(|l| l.holder == worker && self.fetched.contains_key(&l.token))
    }

    /// Ends every lease held by a worker silent for longer than the TTL,
    /// and forgets the worker, and every lease marked fetched longer than
    /// the TTL ago, its holder alive or not. The caller grants the keys
    /// again (see [`regrant`](Self::regrant)).
    pub fn expire(&mut self, now: i64) -> Vec<(InfoHash, Lease)> {
        let ttl = self.ttl;
        let dead: Vec<WorkerId> = self
            .workers
            .iter()
            .filter(|&(_, &seen)| seen + ttl < now)
            .map(|(&w, _)| w)
            .collect();
        // A fetched lease whose commit hasn't come a TTL after the mark
        // expires too, holder alive or not: its batch never reached the
        // store (X-wk-fetched-lease).
        let stuck: Vec<InfoHash> = self
            .fetched
            .iter()
            .filter(|&(t, &(k, marked))| {
                marked + ttl < now && self.leases.get(&k).is_some_and(|l| l.token == *t)
            })
            .map(|(_, &(k, _))| k)
            .collect();
        if dead.is_empty() && stuck.is_empty() {
            return Vec::new();
        }
        for w in &dead {
            self.workers.remove(w);
        }
        let mut expired: Vec<InfoHash> = dead.iter().flat_map(|&w| self.keys_of(w)).collect();
        expired.extend(stuck.into_iter().filter(|k| {
            self.leases
                .get(k)
                .is_some_and(|l| !dead.contains(&l.holder))
        }));
        self.end_all(expired)
    }

    /// Grants an expired lease to another worker under a new token,
    /// keeping its cohort, sources and strategy. Not a new harvest.
    pub fn regrant(&mut self, worker: WorkerId, key: InfoHash, lease: Lease, now: i64) -> Token {
        let token = self.restore(worker, key, RestoredLease::from(lease), now);
        if let Some(l) = self.leases.get_mut(&key).filter(|l| l.token == token) {
            l.finder = lease.finder;
        }
        token
    }

    /// Ends every lease `worker` holds at once and forgets it: it was
    /// revoked or finished draining (§19.6, "returns its leases"). The
    /// caller grants the keys again. Its late reports are stale from now on.
    pub fn evict(&mut self, worker: WorkerId) -> Vec<(InfoHash, Lease)> {
        self.workers.remove(&worker);
        let keys = self.keys_of(worker).collect();
        self.end_all(keys)
    }

    /// Records that `key`'s lease was handed to `worker` on `session`,
    /// if `worker` holds it under `token` and it isn't [`PINNED`].
    pub fn mark_delivered(&mut self, worker: WorkerId, key: &InfoHash, token: Token, session: u64) {
        if self
            .leases
            .get(key)
            .is_some_and(|l| l.holder == worker && l.token == token)
        {
            let mark = self.delivered.entry(token).or_insert(session);
            if *mark != PINNED {
                *mark = session;
            }
        }
    }

    /// Ends the leases `worker` holds that a reconcile on `session` may
    /// return (WK-11b): not in `listed`, not marked fetched, and not
    /// handed to it on `session` itself (one may still be on its way) nor
    /// [`PINNED`]. The worker stays alive; the caller grants the keys
    /// again.
    pub fn reconcile(
        &mut self,
        worker: WorkerId,
        session: u64,
        listed: &HashSet<Token>,
    ) -> Vec<(InfoHash, Lease)> {
        let keys: Vec<InfoHash> = self
            .keys_of(worker)
            .filter_map(|k| self.leases.get(&k).map(|l| (k, l)))
            .filter(|(_, l)| {
                l.holder == worker
                    && !listed.contains(&l.token)
                    && !self.fetched.contains_key(&l.token)
                    && self
                        .delivered
                        .get(&l.token)
                        .is_none_or(|&s| s != session && s != PINNED)
            })
            .map(|(k, _)| k)
            .collect();
        self.end_all(keys)
    }

    pub fn len(&self) -> usize {
        self.leases.len()
    }

    pub fn is_empty(&self) -> bool {
        self.leases.is_empty()
    }

    /// The keys `worker` holds, from the index.
    fn keys_of(&self, worker: WorkerId) -> impl Iterator<Item = InfoHash> + '_ {
        self.by_worker.get(&worker).into_iter().flatten().copied()
    }

    pub fn held_by(&self, worker: WorkerId) -> usize {
        self.by_worker.get(&worker).map_or(0, HashSet::len)
    }

    pub fn ttl_secs(&self) -> i64 {
        self.ttl
    }
}

/// What the [`LeaseAuthority`] reports to whoever does the accounting.
///
/// `harvested`, `lost` and `expired` are called after the authority's lock
/// is released, exactly once per event; `outstanding` is called under it
/// (so gauges are never out of order) and must only store a number. A
/// caller may hold its own locks (the cluster server holds its fleet lock
/// around a claim), so no method may call back into the authority or the
/// server: record and return.
pub trait LeaseEvents: Send + Sync + 'static {
    /// A key was granted for the first time, to any worker: harvested,
    /// once per key across the fleet (§19.3). Re-grants and restores never
    /// call it.
    fn harvested(&self, _key: &InfoHash, _lease: &Lease) {}
    /// A lease ended with a terminal loss reported under its current
    /// token. `reason` is the funnel's loss code (`Loss as u8`).
    fn lost(&self, _key: &InfoHash, _lease: &Lease, _reason: u8) {}
    /// Leases held plus keys waiting for a re-grant, after any change.
    fn outstanding(&self, _n: usize) {}
    /// Leases of silent workers ended by an expiry, whoever ran it.
    fn expired(&self, _n: usize) {}
    /// Remote workers may now be granted keys
    /// ([`LeaseAuthority::serve_remote`]): once per authority, after the
    /// lock is released. Insights' per-worker counts (WK-15) start here.
    fn serving(&self) {}
}

/// Keys committed recently, remembered so a remote claim that raced the
/// commit (its store check ran before the row was written) isn't granted
/// and harvested again. About ten seconds of commits at the §19.8 ingest
/// target. A key reported lost as [`LOSS_BLOCKED`] is remembered the same
/// way ([`LeaseAuthority::report`]).
pub const RECENT_COMMITS: usize = 16_384;

/// `funnel::Loss::Blocked` (`lodestar-sources`, persisted): a floor drop.
/// A worker reports it for a key the hash lists or the floor refused, and
/// a re-grant reports it for a key the store check found held.
pub(crate) const LOSS_BLOCKED: u8 = 7;

/// `funnel::Loss::Evicted`: a key handed back that no longer fits
/// the queue of keys waiting for a re-grant (past a worker's allowance, or
/// past [`MAX_PENDING`]). It isn't granted again; a source finds it anew.
pub(crate) const LOSS_EVICTED: u8 = 8;

/// `funnel::Loss::Oversize`: the dict is larger than the reporter fetches.
/// From a remote worker it hands the key to the built-in worker instead
/// ([`LeaseAuthority::hand_to_local`]).
pub const LOSS_OVERSIZE: u8 = 5;

/// Keys handed to the built-in worker remembered at most, so none is
/// handed back twice; the oldest is forgotten first.
pub const HANDED_BACK: usize = 16_384;

/// Keys one remote worker may hand to the built-in worker per
/// [`HAND_BACK_WINDOW_SECS`]; past it, its oversize reports are losses, as
/// before hand-backs. The built-in worker grows one large dict at a time,
/// so it can't take many more than this from the whole fleet in an hour
/// anyway, while a worker reporting random keys as too large could
/// otherwise keep the built-in worker's fetch intake (shared with its own
/// discoveries) full. The runner's call (2026-11-15).
pub const HAND_BACK_ALLOWANCE: usize = 120;

/// The window [`HAND_BACK_ALLOWANCE`] and [`SWARM_HAND_BACK_ALLOWANCE`]
/// count over.
pub const HAND_BACK_WINDOW_SECS: i64 = 3600;

/// Keys one remote worker may hand to the built-in worker per
/// [`HAND_BACK_WINDOW_SECS`] because its record of the key carries a second
/// swarm hash ([`LeaseAuthority::hand_swarm_to_local`]), counted apart from
/// [`HAND_BACK_ALLOWANCE`]. The runner's call (2026-12-17).
pub const SWARM_HAND_BACK_ALLOWANCE: usize = 600;

/// The most keys that wait for a re-grant at once. A key handed back past
/// it is dropped ([`LOSS_EVICTED`]).
pub const MAX_PENDING: usize = 262_144;

/// While this many keys wait for a re-grant, no remote claim gets a lease
/// for a key that isn't in flight already: the waiting keys go out first.
/// Half of [`MAX_PENDING`], leaving room for leases already out to come
/// back.
pub const PENDING_HIGH_WATER: usize = MAX_PENDING / 2;

/// The most of the waiting queue one remote worker's keys may take: an
/// eighth of [`PENDING_HIGH_WATER`]. Past it, keys it hands back are
/// dropped, so no one worker can bring on the backlog alone.
pub const MAX_PENDING_PER_WORKER: usize = PENDING_HIGH_WATER / 8;

/// The window a worker's return allowance counts over: it starts at the
/// first hand-back after the last one ended (a fixed window, not a rolling
/// one, so up to twice the allowance can land around its edge).
pub const RETURN_WINDOW_SECS: i64 = 3600;

/// A remote worker may hand back (expired, evicted, reconciled away or
/// drained, marked fetched or not) this share of its lease cap per [`RETURN_WINDOW_SECS`]
/// for a re-grant, and at least [`MIN_RETURN_ALLOWANCE`] (never more than
/// the cap, nor [`MAX_PENDING_PER_WORKER`]). Past that its keys are dropped
/// and it rests for a lease TTL.
const RETURN_SHARE: usize = 8;
pub const MIN_RETURN_ALLOWANCE: usize = 1_024;

/// Places `order` may hold past twice the queue before it's compacted.
const ORDER_SLACK: usize = 1_024;

/// Keys one re-grant looks at, per key it may grant: a bound on the work
/// done under the authority's lock.
const REGRANT_LOOK: usize = 4;

/// How long a worker that stopped on its own (`Drained`) gets no new or
/// re-granted keys ([`LeaseAuthority::rest`]).
pub const REST_AFTER_DRAIN_SECS: i64 = 120;

/// What [`LeaseAuthority::fetched`] made of a `Fetched` report, decided
/// under one lock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FetchedReport {
    /// The sender holds the key under that token: the lease is marked.
    Marked(Lease),
    /// The key has no lease, isn't waiting for a re-grant, and was
    /// committed (or lost as blocked) lately: the commit beat the report,
    /// the usual order (`Fetched` goes out on `Accepted`). The recent
    /// commits are keys only, so this doesn't check the sender or token.
    Committed,
    /// Anything else: a lease under another token or holder, a key
    /// waiting for a re-grant, or a key this run doesn't know (or
    /// committed too long ago to remember: [`RECENT_COMMITS`]).
    Stale,
}

/// One answer of [`LeaseAuthority::claim_batch`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchAnswer {
    /// `harvested`: a new key, counted once.
    Claimed { claimed: Claimed, harvested: bool },
    /// Nothing given: a new key over what the admission allowed, or a key
    /// that waits for its saved row ([`LeaseAuthority::follow_saves`]),
    /// which may be leased already. The worker claims it again later.
    Busy,
    /// A new key over the claimer's own lease cap
    /// ([`LeaseAuthority::set_lease_cap`], CLUSTER-02): not leased. The
    /// worker claims again once it holds fewer.
    Capped,
    /// Committed moments ago (a remote claim racing the commit): stored.
    Committed,
}

/// What [`LeaseAuthority::outstanding_remote`] returns.
fn outstanding(s: &AuthorityState) -> Vec<Outstanding> {
    let held = s
        .table
        .leases
        .iter()
        .filter(|(_, l)| l.holder != WorkerId::LOCAL)
        .map(|(k, l)| (*k, RestoredLease::from(*l), Some((l.holder, l.token))));
    let waiting = s
        .pending
        .iter()
        .map(|(k, l)| (*k, RestoredLease::from(*l), None));
    held.chain(waiting).collect()
}

/// Keys granted again to one worker, with their new tokens.
pub type Regranted = Vec<(InfoHash, Token)>;

/// One re-grant target while [`LeaseAuthority::regrant_pending`] runs.
struct Load {
    held: usize,
    worker: WorkerId,
    got: Regranted,
    /// New keys it may still take under its cap.
    room: usize,
    resting: bool,
}

/// No accounting (a cluster server running on its own, and tests).
#[derive(Debug, Clone, Copy, Default)]
pub struct NoEvents;

impl LeaseEvents for NoEvents {}

/// Recent commits: each key's latest commit number, and `(number, key)` in
/// commit order.
type Recent = (HashMap<InfoHash, u64>, VecDeque<(u64, InfoHash)>);

#[derive(Debug)]
struct AuthorityState {
    table: LeaseTable,
    /// Leases that ended without an outcome (expired, evicted), waiting to
    /// be granted again. A key here is still in flight: a claim for it
    /// takes it over as a re-grant, never as a new harvest.
    pending: HashMap<InfoHash, Lease>,
    /// `pending`'s keys in waiting order: oldest first, except that a key
    /// whose store check couldn't answer goes to the back and one whose
    /// delivery failed to the front. May hold keys no longer pending;
    /// they're skipped, and it's cleared whenever `pending` empties.
    order: VecDeque<InfoHash>,
    /// Kept only once remote workers are allowed ([`LeaseAuthority::serve_remote`]),
    /// so a single machine pays nothing. Each key maps to the sequence
    /// number of its latest commit; the queue holds `(seq, key)` in commit
    /// order, and an entry is evicted only if it is still that key's latest
    /// (a re-commit takes a new slot, so its old one never evicts it).
    recent: Option<Recent>,
    /// Commits remembered so far (a sequence number, see
    /// [`LeaseAuthority::commit_seq`]).
    commits: u64,
    /// The most leases one remote worker may hold (CLUSTER-02): `caps`'
    /// entry for it, else `cap`. `None` until the cluster server sets one:
    /// no cap. The built-in worker is never capped.
    cap: Option<usize>,
    caps: HashMap<WorkerId, usize>,
    /// The source every remote worker's claim counts under
    /// ([`LeaseAuthority::set_remote_source`]). `None` until the
    /// coordinator sets it: a claim's own id is kept.
    remote_source: Option<SourceId>,
    /// How many of `pending`'s keys each remote worker held last (its
    /// `Lease::holder` there). They count against its cap until they're
    /// granted again, so handing keys back never frees room. A worker with
    /// none has no entry.
    parked: HashMap<WorkerId, usize>,
    /// Each remote worker's hand-backs in the current window, and its rest.
    returns: HashMap<WorkerId, Returns>,
    /// The latest time (Unix seconds) any call gave: the clock for the
    /// calls that take none ([`LeaseAuthority::evict`],
    /// [`LeaseAuthority::reconcile`]).
    latest: i64,
    /// Keys a remote worker found too large and handed to the built-in
    /// worker, oldest first: each is handed back once.
    handed: (HashSet<InfoHash>, VecDeque<InfoHash>),
    /// Each remote worker's hand-backs in the current window: when it
    /// began, and how many. Only workers that handed back within the last
    /// [`HAND_BACK_WINDOW_SECS`] stay: a lapsed entry is dropped when any
    /// worker starts a new window ([`LeaseAuthority::hand_to_local`]).
    hand_backs: HashMap<WorkerId, (i64, usize)>,
    /// [`HAND_BACK_ALLOWANCE`], lifted only by tests.
    hand_back_allowance: usize,
    /// The same as `hand_backs`, for keys whose record carries a second
    /// swarm hash ([`SWARM_HAND_BACK_ALLOWANCE`]).
    swarm_backs: HashMap<WorkerId, (i64, usize)>,
    /// Remote leases restored under their own tokens at the start
    /// ([`LeaseAuthority::restore_held`]), not yet vetted against their
    /// holders' standing and caps ([`LeaseAuthority::vet_restored`]).
    restored: Vec<(InfoHash, Token)>,
    /// Tokens of leases restored to their holders whose holder hasn't
    /// listed them in a reconcile yet. One that ends without an outcome
    /// (its holder never came back) waits as a key the built-in worker
    /// held, charging its holder nothing: the holder may be down with the
    /// rest of the host. Bounded by the leases restored at the start.
    unconfirmed: HashSet<Token>,
    saves: SaveSignals,
}

/// Wakes the two sides of [`SavedLeases`].
#[derive(Debug, Clone, Default)]
struct SaveSignals {
    /// Saved rows are waiting to be updated.
    todo: Arc<tokio::sync::Notify>,
    /// Keys that waited for their saved row may be granted.
    free: Arc<tokio::sync::Notify>,
}

/// Which allowance a hand-back counts against.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Allowance {
    /// [`HAND_BACK_ALLOWANCE`].
    Oversize,
    /// [`SWARM_HAND_BACK_ALLOWANCE`].
    Swarm,
}

/// A remote worker's keys handed back unfetched in the window that began at
/// `since`, and until when it rests (no new or re-granted keys).
#[derive(Debug, Clone, Copy, Default)]
struct Returns {
    since: i64,
    count: usize,
    rest_until: i64,
}

impl AuthorityState {
    fn in_flight(&self) -> usize {
        self.table.len() + self.pending.len()
    }

    /// The worker's lease cap; `None`: uncapped.
    fn cap_of(&self, worker: WorkerId) -> Option<usize> {
        if worker == WorkerId::LOCAL {
            return None;
        }
        self.caps.get(&worker).copied().or(self.cap)
    }

    /// Whether `worker` rests at `now`: no new or re-granted keys.
    fn resting(&self, worker: WorkerId, now: i64) -> bool {
        worker != WorkerId::LOCAL
            && self
                .returns
                .get(&worker)
                .is_some_and(|r| now < r.rest_until)
    }

    fn parked_by(&self, worker: WorkerId) -> usize {
        self.parked.get(&worker).copied().unwrap_or(0)
    }

    /// New leases `worker` may still be given under its cap at `now`: none
    /// while it rests, and its keys waiting for a re-grant count as held.
    fn room(&self, worker: WorkerId, now: i64) -> usize {
        if self.resting(worker, now) {
            return 0;
        }
        self.cap_of(worker).map_or(usize::MAX, |cap| {
            cap.saturating_sub(self.table.held_by(worker) + self.parked_by(worker))
        })
    }

    /// Keys `worker` may hand back per window for a re-grant.
    fn allowance(&self, worker: WorkerId) -> usize {
        self.cap_of(worker).map_or(usize::MAX, |cap| {
            (cap / RETURN_SHARE)
                .max(MIN_RETURN_ALLOWANCE)
                .min(cap)
                .min(MAX_PENDING_PER_WORKER)
        })
    }

    fn count_parked(&mut self, worker: WorkerId) {
        if worker != WorkerId::LOCAL {
            *self.parked.entry(worker).or_default() += 1;
        }
    }

    fn uncount_parked(&mut self, worker: WorkerId) {
        if let Some(n) = self.parked.get_mut(&worker) {
            *n -= 1;
            if *n == 0 {
                self.parked.remove(&worker);
            }
        }
    }

    /// Puts a key in the waiting queue, at the front or the back. A key
    /// that doesn't fit ([`MAX_PENDING`]) comes back, to be reported lost.
    #[must_use]
    fn park(&mut self, key: InfoHash, lease: Lease, front: bool) -> Option<(InfoHash, Lease)> {
        match self.pending.get(&key).map(|l| l.holder) {
            Some(old) => self.uncount_parked(old),
            None if self.pending.len() >= MAX_PENDING => {
                // Dropped as lost: terminal.
                self.table.forget_accepted(&key);
                return Some((key, lease));
            }
            None if front => self.order.push_front(key),
            None => self.order.push_back(key),
        }
        self.count_parked(lease.holder);
        self.pending.insert(key, lease);
        // It's to be granted again: its saved row first.
        self.table.saved.want(&key);
        None
    }

    /// Takes a key out of the waiting queue.
    fn unpark(&mut self, key: &InfoHash) -> Option<Lease> {
        let lease = self.pending.remove(key)?;
        if self.pending.is_empty() {
            self.order.clear();
        } else if self.order.len() > 2 * self.pending.len() + ORDER_SLACK {
            // Keys taken out leave their place behind, and a key parked
            // again gets a second one: drop those places (keeping each
            // waiting key's first) once they're half of `order`, so it
            // stays within twice the queue.
            let pending = &self.pending;
            let mut seen = HashSet::with_capacity(pending.len());
            self.order
                .retain(|k| pending.contains_key(k) && seen.insert(*k));
        }
        self.uncount_parked(lease.holder);
        Some(lease)
    }

    /// Parks leases that ended without an outcome. A remote worker's count
    /// against its allowance for the window, marked fetched or not (a mark
    /// is the worker's own word): past it the key is dropped and the
    /// worker rests for a lease TTL. The built-in worker's always wait
    /// (room permitting), and so does a lease restored to its holder that
    /// the holder hasn't listed since (`unconfirmed`), as the built-in
    /// worker's. Returns the keys dropped.
    fn take_back_ended(
        &mut self,
        ended: Vec<(InfoHash, Lease)>,
        now: i64,
    ) -> Vec<(InfoHash, Lease)> {
        let ttl = self.table.ttl_secs();
        let mut dropped = Vec::new();
        for (key, mut lease) in ended {
            if self.unconfirmed.remove(&lease.token) {
                lease.holder = WorkerId::LOCAL;
            }
            let w = lease.holder;
            if w != WorkerId::LOCAL {
                let allowance = self.allowance(w);
                let full = self.parked_by(w) >= MAX_PENDING_PER_WORKER;
                let r = self.returns.entry(w).or_default();
                if now.saturating_sub(r.since) >= RETURN_WINDOW_SECS {
                    r.since = now;
                    r.count = 0;
                }
                if full || r.count >= allowance {
                    r.rest_until = r.rest_until.max(now.saturating_add(ttl));
                    // Dropped as lost: terminal.
                    self.table.forget_accepted(&key);
                    dropped.push((key, lease));
                    continue;
                }
                r.count += 1;
            }
            dropped.extend(self.park(key, lease, false));
        }
        dropped
    }

    /// Whether a claim for `key` would make a new lease (not one held).
    fn would_lease(&self, key: &InfoHash) -> bool {
        self.table.get(key).is_none()
    }

    /// Whether `worker` can't be given `key`, nor a remote holder be told
    /// of its lease on it, yet: the saved fetch queue still names a lease
    /// of it that has ended ([`SavedLeases`]).
    fn waits_for_save(&self, worker: WorkerId, key: &InfoHash) -> bool {
        if worker == WorkerId::LOCAL {
            return false;
        }
        match self.table.get(key) {
            None => self.table.saved.holds_back(key),
            Some(l) => l.holder != WorkerId::LOCAL && self.table.saved.names(key),
        }
    }

    fn committed_recently(&self, worker: WorkerId, key: &InfoHash) -> bool {
        worker != WorkerId::LOCAL
            && self.table.get(key).is_none()
            && !self.pending.contains_key(key)
            && self
                .recent
                .as_ref()
                .is_some_and(|(seqs, _)| seqs.contains_key(key))
    }

    /// A commit under `token`, no longer `key`'s lease (X-cluster-funnel-
    /// commit). If that lease ended with accepted results (its holder's
    /// batch was accepted while the token was current, and the lease
    /// expired before the writer committed it), the committed row is the
    /// key's in-flight item: whatever stands for it now, waiting for a
    /// re-grant or re-granted to another worker, ends here, once, and the
    /// lease comes back for the funnel, credited to the worker that
    /// fetched it. Any other stale token settles nothing (§19.8): a lease
    /// that ended silent, with no accepted results, a token never issued,
    /// or one held by another worker.
    fn settle(&mut self, key: &InfoHash, token: Token, worker: WorkerId) -> Option<Lease> {
        let ended = self.table.ended_accepted(key, token, worker)?;
        // Whatever stands for it now: waiting for a re-grant, or
        // re-granted. Nothing, once a re-grant's store check found the row
        // stored (an entry outlives only that): the commit counts it.
        let standing = match self.unpark(key) {
            Some(lease) => Some(lease),
            None => {
                let current = self.table.get(key).map(|l| l.token);
                current.and_then(|t| self.table.release(key, t))
            }
        };
        self.table.forget_accepted(key);
        self.remember_commit(*key);
        Some(Lease {
            holder: worker,
            token,
            ..standing.unwrap_or(ended)
        })
    }

    fn remember_commit(&mut self, key: InfoHash) {
        if let Some((seqs, order)) = &mut self.recent {
            self.commits += 1;
            let seq = self.commits;
            seqs.insert(key, seq);
            order.push_back((seq, key));
            while order.len() > RECENT_COMMITS {
                let Some((old_seq, old)) = order.pop_front() else {
                    break;
                };
                if seqs.get(&old) == Some(&old_seq) {
                    seqs.remove(&old);
                }
            }
        }
    }

    /// One claim. The second value is the new lease, if it was a harvest.
    /// A claim by any worker but the key's finder clears
    /// [`Lease::finder`], held or waiting.
    fn claim(&mut self, worker: WorkerId, c: Claim, now: i64) -> (Claimed, Option<Lease>) {
        // The local-only marker is the built-in worker's: a remote worker's
        // claim never carries it onto a lease (its finds are the DHT's),
        // so a remote lease is never local-only. Only a claim in the
        // refetch cohort is rewritten: a plugin's own strategy 200 from a
        // real hour is its own, and kept.
        let c = if worker != WorkerId::LOCAL
            && c.strategy == LOCAL_ONLY_STRATEGY
            && c.at.div_euclid(3600) == LOCAL_ONLY_COHORT
        {
            Claim { strategy: 0, ..c }
        } else {
            c
        };
        // The coordinator says what a remote find's source is, not the
        // worker, for a new lease and for one it only adds itself to.
        let c = match self.remote_source {
            Some(source) if worker != WorkerId::LOCAL => Claim { source, ..c },
            _ => c,
        };
        // A waiting key only the built-in worker may fetch stays waiting:
        // a remote claimer hears it's held, as for a key leased here.
        if worker != WorkerId::LOCAL
            && let Some(lease) = self.pending.get(&c.key).filter(|l| l.local_only())
        {
            return (
                Claimed::Held {
                    holder: lease.holder,
                    token: lease.token,
                },
                None,
            );
        }
        if let Some(mut lease) = self.unpark(&c.key) {
            lease.sources |= 1u64 << c.source.get();
            if lease.finder != Some(worker) {
                lease.finder = None;
            }
            let token = self.table.regrant(worker, c.key, lease, now);
            return (Claimed::Granted(token), None);
        }
        let claimed = self.table.claim(worker, c, now);
        let fresh = match claimed {
            Claimed::Granted(_) => self.table.get(&c.key).copied(),
            Claimed::Held { .. } => None,
        };
        (claimed, fresh)
    }
}

/// What [`LeaseAuthority::hand_to_local`] did with a report.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HandBack {
    /// Granted to the built-in worker under this token.
    Handed(Token, Lease),
    /// Handed back before: ended as a loss.
    Lost(Lease),
    /// The reporter didn't hold the key under that token.
    Stale,
}

/// The coordinator's one lease authority (§19.3): every grant, local or
/// remote, goes through it. Cheap to share (`Arc`); the lock is held only
/// for map operations, never across an `.await`, and never while calling
/// [`LeaseEvents::harvested`] or [`LeaseEvents::lost`].
///
/// The built-in worker ([`WorkerId::LOCAL`]) runs in the coordinator's own
/// process and can't go silent, and never reports `Fetched` (its results
/// go straight to the writer), so its leases never expire; they end only
/// by commit, loss or eviction.
pub struct LeaseAuthority {
    state: Mutex<AuthorityState>,
    events: Arc<dyn LeaseEvents>,
}

impl std::fmt::Debug for LeaseAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let s = self.lock();
        f.debug_struct("LeaseAuthority")
            .field("leases", &s.table.len())
            .field("pending", &s.pending.len())
            .finish_non_exhaustive()
    }
}

impl LeaseAuthority {
    pub fn new(epoch: u32, ttl_secs: i64, events: Arc<dyn LeaseEvents>) -> LeaseAuthority {
        LeaseAuthority {
            state: Mutex::new(AuthorityState {
                table: LeaseTable::new(epoch, ttl_secs),
                pending: HashMap::new(),
                order: VecDeque::new(),
                recent: None,
                commits: 0,
                cap: None,
                caps: HashMap::new(),
                remote_source: None,
                parked: HashMap::new(),
                returns: HashMap::new(),
                latest: 0,
                handed: (HashSet::new(), VecDeque::new()),
                hand_backs: HashMap::new(),
                hand_back_allowance: HAND_BACK_ALLOWANCE,
                swarm_backs: HashMap::new(),
                restored: Vec::new(),
                unconfirmed: HashSet::new(),
                saves: SaveSignals::default(),
            }),
            events,
        }
    }

    /// Sets the most leases one remote worker may hold, for workers
    /// without a cap of their own (CLUSTER-02). Claims for new keys past
    /// it are [`BatchAnswer::Capped`], and re-grants pass it by; leases
    /// already held are kept. The built-in worker is never capped.
    pub fn set_lease_cap(&self, cap: Option<usize>) {
        self.lock().cap = cap;
    }

    /// Counts every remote worker's claim under `source`. A remote worker
    /// finds keys through the DHT only, and source ids are the
    /// coordinator's own, so this is its DHT source. Set before the cluster
    /// port is served. Once source plugins may run on workers, a claim has
    /// to name its plugin, and this has to change.
    pub fn set_remote_source(&self, source: SourceId) {
        self.lock().remote_source = Some(source);
    }

    /// What [`set_remote_source`](Self::set_remote_source) set.
    pub fn remote_source(&self) -> Option<SourceId> {
        self.lock().remote_source
    }

    /// Sets `worker`'s own lease cap (from its assignment); `None` goes
    /// back to the default ([`set_lease_cap`](Self::set_lease_cap)).
    pub fn set_worker_cap(&self, worker: WorkerId, cap: Option<usize>) {
        let mut s = self.lock();
        match cap {
            Some(cap) => s.caps.insert(worker, cap),
            None => s.caps.remove(&worker),
        };
    }

    /// `worker`'s lease cap now; `None`: uncapped.
    pub fn lease_cap(&self, worker: WorkerId) -> Option<usize> {
        self.lock().cap_of(worker)
    }

    /// Starts remembering recent commits, for remote claims (the cluster
    /// server calls it when it's built on this authority).
    pub fn serve_remote(&self) {
        let mut s = self.lock();
        let first = s.recent.is_none();
        if first {
            s.recent = Some((HashMap::new(), VecDeque::new()));
        }
        drop(s);
        if first {
            self.events.serving();
        }
    }

    pub fn ttl_secs(&self) -> i64 {
        self.lock().table.ttl_secs()
    }

    /// The commit sequence number. A caller takes it before checking the
    /// store and passes it to [`claim_batch`](Self::claim_batch), which then
    /// knows whether every commit since that check is still remembered.
    pub fn commit_seq(&self) -> u64 {
        self.lock().commits
    }

    fn lock(&self) -> MutexGuard<'_, AuthorityState> {
        // Every operation leaves the maps consistent, so a panic elsewhere
        // while holding the lock doesn't poison the fleet.
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The lock, noting `now` as the latest time seen.
    fn lock_at(&self, now: i64) -> MutexGuard<'_, AuthorityState> {
        let mut s = self.lock();
        s.latest = s.latest.max(now);
        s
    }

    fn gauge(&self, s: &AuthorityState) {
        // Every change to the leases ends here: saved rows may wait now.
        if !s.table.saved.saving && !s.table.saved.todo.is_empty() {
            s.saves.todo.notify_one();
        }
        self.events.outstanding(s.in_flight());
    }

    /// Reports keys dropped from the waiting queue as lost
    /// ([`LOSS_EVICTED`]), once each. Call it after the lock is released.
    fn dropped(&self, dropped: &[(InfoHash, Lease)]) {
        for (key, lease) in dropped {
            self.events.lost(key, lease, LOSS_EVICTED);
        }
    }

    /// Claims a newly found key for `worker`. A key waiting for a re-grant
    /// is granted to the claimer under a new token, keeping its cohort, and
    /// isn't harvested again.
    ///
    /// For the built-in worker. A remote worker's claims go through
    /// [`claim_batch`](Self::claim_batch).
    pub fn claim(&self, worker: WorkerId, c: Claim, now: i64) -> Claimed {
        let mut s = self.lock_at(now);
        let (claimed, fresh) = s.claim(worker, c, now);
        self.gauge(&s);
        drop(s);
        if let Some(lease) = fresh {
            self.events.harvested(&c.key, &lease);
        }
        claimed
    }

    /// Claims a batch under one lock, for a remote worker. `admit`, if
    /// given, is asked once how many of the keys that would get a new lease
    /// (not ones already held) may get one now; the rest are
    /// [`BatchAnswer::Busy`]. A remote claim for a key committed moments ago
    /// is [`BatchAnswer::Committed`]. `checked_at` is the
    /// [`commit_seq`](Self::commit_seq) taken before the caller's store
    /// check: if more than [`RECENT_COMMITS`] commits have happened since,
    /// some may have been forgotten, so no key gets a new lease (all are
    /// `Busy`; the worker claims again).
    pub fn claim_batch(
        &self,
        worker: WorkerId,
        claims: &[Claim],
        now: i64,
        admit: Option<&dyn Fn(usize) -> usize>,
        checked_at: Option<u64>,
    ) -> Vec<BatchAnswer> {
        let mut s = self.lock_at(now);
        let forgotten =
            checked_at.is_some_and(|seq| s.commits.saturating_sub(seq) > RECENT_COMMITS as u64);
        // Too many keys wait for a re-grant: a key not in flight yet gets
        // no lease (the remote claims of waiting keys still take them).
        let backlog = worker != WorkerId::LOCAL && s.pending.len() >= PENDING_HIGH_WATER;
        let mut allowed = match admit {
            _ if forgotten => 0,
            Some(admit) => {
                // Keys past the worker's cap aren't asked about.
                let new = claims
                    .iter()
                    .filter(|c| {
                        s.would_lease(&c.key)
                            && !s.committed_recently(worker, &c.key)
                            && !s.waits_for_save(worker, &c.key)
                    })
                    .count()
                    .min(s.room(worker, now));
                if new == 0 { 0 } else { admit(new).min(new) }
            }
            None => usize::MAX,
        };
        // The worker's own cap (CLUSTER-02), on top of the admission.
        let mut room = s.room(worker, now);
        let mut fresh_leases = Vec::new();
        let answers: Vec<BatchAnswer> = claims
            .iter()
            .map(|c| {
                if s.committed_recently(worker, &c.key) {
                    return BatchAnswer::Committed;
                }
                // The holder's own claim on a lease whose result it already
                // delivered: answered as committed, never with the lease,
                // however long the commit takes (X-wk-fetched-lease). The
                // claim's source still joins the lease.
                if s.table.is_fetched(worker, &c.key) {
                    let _ = s.claim(worker, *c, now);
                    return BatchAnswer::Committed;
                }
                if s.waits_for_save(worker, &c.key) {
                    s.table.saved.want(&c.key);
                    return BatchAnswer::Busy;
                }
                if s.would_lease(&c.key) {
                    // Forgotten commits deny everything as busy, cap or not.
                    if room == 0 && !forgotten {
                        return BatchAnswer::Capped;
                    }
                    if allowed == 0 || (backlog && !s.pending.contains_key(&c.key)) {
                        return BatchAnswer::Busy;
                    }
                    allowed -= 1;
                    room -= 1;
                }
                let (claimed, fresh) = s.claim(worker, *c, now);
                if let Some(lease) = fresh {
                    fresh_leases.push((c.key, lease));
                }
                BatchAnswer::Claimed {
                    claimed,
                    harvested: fresh.is_some(),
                }
            })
            .collect();
        self.gauge(&s);
        drop(s);
        for (key, lease) in &fresh_leases {
            self.events.harvested(key, lease);
        }
        answers
    }

    /// Re-establishes a lease saved by the previous run (not a harvest).
    pub fn restore(
        &self,
        worker: WorkerId,
        key: InfoHash,
        lease: RestoredLease,
        now: i64,
    ) -> Token {
        let mut s = self.lock_at(now);
        s.unpark(&key);
        let token = s.table.restore(worker, key, lease, now);
        self.gauge(&s);
        token
    }

    /// Re-establishes a remote worker's lease saved by the previous run,
    /// under its own token (not a harvest): its reconcile then finds it
    /// held, and nobody else fetches the key (X-cluster-reconcile-keys).
    /// Its holder gets a lease TTL from now to come back. `false` and
    /// nothing changed if it can't be ([`LeaseTable::restore_held`]): the
    /// caller restores the key as before. Call each before any other
    /// restore or grant.
    pub fn restore_held(
        &self,
        worker: WorkerId,
        key: InfoHash,
        token: Token,
        lease: RestoredLease,
        now: i64,
    ) -> bool {
        let mut s = self.lock_at(now);
        if s.pending.contains_key(&key) || !s.table.restore_held(worker, key, token, lease, now) {
            return false;
        }
        s.restored.push((key, token));
        s.unconfirmed.insert(token);
        self.gauge(&s);
        true
    }

    /// The epoch the next token is issued in: above every token restored
    /// with [`restore_held`](Self::restore_held).
    pub fn epoch(&self) -> u32 {
        self.lock().table.epoch()
    }

    /// Vets the leases [`restore_held`](Self::restore_held) gave back, once
    /// the cluster can judge their holders: one whose holder `stands`
    /// doesn't vouch for (revoked, unknown, quarantined or being purged)
    /// ends and waits for a re-grant as a key the built-in worker held (no
    /// loss, no allowance charged, no holder preferred). A restart never
    /// undoes a revocation or a purge. A holder that stands keeps every
    /// restored lease, past its cap or not: the cap only holds back new
    /// grants until it holds fewer, as a lowered cap does (a lease taken
    /// back would be fetched twice, by a holder that hasn't been told).
    /// `stands` runs outside the authority's lock, once per holder.
    /// Returns how many went back.
    pub fn vet_restored(&self, stands: &dyn Fn(WorkerId) -> bool) -> usize {
        let restored = std::mem::take(&mut self.lock().restored);
        let mut holders: Vec<WorkerId> = {
            let s = self.lock();
            restored
                .iter()
                .filter_map(|(k, t)| s.table.get(k).filter(|l| l.token == *t))
                .map(|l| l.holder)
                .collect()
        };
        holders.sort_unstable();
        holders.dedup();
        let refused: HashSet<WorkerId> = holders.into_iter().filter(|&w| !stands(w)).collect();
        let mut s = self.lock();
        let mut dropped = Vec::new();
        let mut back = 0;
        for (key, token) in restored {
            let Some(lease) = s.table.get(&key).copied().filter(|l| l.token == token) else {
                continue;
            };
            if !refused.contains(&lease.holder) {
                continue;
            }
            s.unconfirmed.remove(&token);
            if let Some(lease) = s.table.release(&key, token) {
                let lease = Lease {
                    holder: WorkerId::LOCAL,
                    ..lease
                };
                dropped.extend(s.park(key, lease, false));
                back += 1;
            }
        }
        self.gauge(&s);
        drop(s);
        self.dropped(&dropped);
        back
    }

    /// [`restore`](Self::restore), only if `key` is neither leased, nor
    /// waiting for a re-grant, nor committed recently (a commit since the
    /// caller's store check: [`RECENT_COMMITS`]), checked and done under one
    /// lock: the token, or `None` and nothing changed. For a late result (plan Q7, WK-9),
    /// which may never take over a key in flight.
    ///
    /// `checked_at` is the [`commit_seq`](Self::commit_seq) taken before the
    /// caller's store check: if more commits than are remembered happened
    /// since, one of them may have been this key's, so it's refused (as
    /// [`claim_batch`](Self::claim_batch) does).
    pub fn restore_if_free(
        &self,
        worker: WorkerId,
        key: InfoHash,
        lease: RestoredLease,
        now: i64,
        checked_at: u64,
    ) -> Option<Token> {
        let mut s = self.lock_at(now);
        let forgotten = s.commits.saturating_sub(checked_at) > RECENT_COMMITS as u64;
        let committed = forgotten
            || s.recent
                .as_ref()
                .is_some_and(|(seqs, _)| seqs.contains_key(&key));
        if s.table.get(&key).is_some() || s.pending.contains_key(&key) || committed {
            return None;
        }
        let token = s.table.restore(worker, key, lease, now);
        // Held for a result already in hand: a reconcile never returns it
        // (WK-11b).
        s.table.delivered.insert(token, PINNED);
        self.gauge(&s);
        Some(token)
    }

    pub fn heartbeat(&self, worker: WorkerId, now: i64) {
        self.lock_at(now).table.heartbeat(worker, now);
    }

    /// Who may be sent peer hints for `key` under `token`: its holder. No
    /// remote one while the key waits for its saved row
    /// ([`follow_saves`](Self::follow_saves)): it isn't told of the lease
    /// until then.
    pub fn hint_holder(&self, key: &InfoHash, token: Token) -> Option<WorkerId> {
        let s = self.lock();
        let holder = s.table.get(key).filter(|l| l.token == token)?.holder;
        (!s.waits_for_save(holder, key)).then_some(holder)
    }

    /// The key's lease, if `token` is still current.
    pub fn current(&self, key: &InfoHash, token: Token) -> Option<Lease> {
        self.lock()
            .table
            .get(key)
            .filter(|l| l.token == token)
            .copied()
    }

    pub fn get(&self, key: &InfoHash) -> Option<Lease> {
        self.lock().table.get(key).copied()
    }

    /// Ends a lease whose key was committed, by token alone. `None` if
    /// `token` was stale. Tokens are predictable (`epoch << 32 | seq`), so
    /// this is for the coordinator's own commit path; a commit on a remote
    /// worker's behalf goes through [`commit`](Self::commit), which checks
    /// the holder too.
    pub fn release(&self, key: &InfoHash, token: Token) -> Option<Lease> {
        let mut s = self.lock();
        // The built-in worker's leases are never marked fetched, so a
        // stale token here settles nothing ([`AuthorityState::settle`]).
        let lease = s.table.release(key, token);
        if lease.is_some() {
            s.table.forget_accepted(key);
            s.remember_commit(*key);
        }
        self.gauge(&s);
        lease
    }

    /// Ends a lease whose key was committed, only if `worker` holds it under
    /// `token`.
    pub fn commit(&self, worker: WorkerId, key: &InfoHash, token: Token) -> Option<Lease> {
        let mut s = self.lock();
        let holds = s
            .table
            .get(key)
            .is_some_and(|l| l.holder == worker && l.token == token);
        let lease = if holds {
            let lease = s.table.release(key, token);
            if lease.is_some() {
                s.table.forget_accepted(key);
                s.remember_commit(*key);
            }
            lease
        } else {
            s.settle(key, token, worker)
        };
        self.gauge(&s);
        lease
    }

    /// Whether `worker` holds `key` under `token` now: the lease, if so.
    pub fn held(&self, worker: WorkerId, key: &InfoHash, token: Token) -> Option<Lease> {
        self.lock()
            .table
            .get(key)
            .filter(|l| l.holder == worker && l.token == token)
            .copied()
    }

    /// The holder's batch carrying `key`'s result was accepted
    /// (`Outcome::Fetched`): the lease stays for the commit, marked so the
    /// holder's own claims no longer get it back, and expires a TTL after
    /// the mark if the commit never comes: [`FetchedReport::Marked`]. Only
    /// if `worker` holds the key under `token`; otherwise nothing is
    /// marked, and the report is [`FetchedReport::Committed`] if the key
    /// was committed lately (with no lease or re-grant since), else
    /// [`FetchedReport::Stale`]. One lock for the mark and the answer, so a
    /// commit can't land in between.
    pub fn fetched(
        &self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        now: i64,
    ) -> FetchedReport {
        let mut s = self.lock_at(now);
        if let Some(lease) = s.table.mark_fetched(worker, key, token, now) {
            return FetchedReport::Marked(lease);
        }
        let committed = s.table.get(key).is_none()
            && !s.pending.contains_key(key)
            && s.recent
                .as_ref()
                .is_some_and(|(seqs, _)| seqs.contains_key(key));
        if committed {
            FetchedReport::Committed
        } else {
            FetchedReport::Stale
        }
    }

    /// The holder lost the key: ends the lease and reports the loss once.
    /// `None` (nothing counted) if `token` was stale.
    pub fn lost(&self, key: &InfoHash, token: Token, reason: u8) -> Option<Lease> {
        let lease = {
            let mut s = self.lock();
            let lease = s.table.release(key, token);
            if lease.is_some() {
                s.table.forget_accepted(key);
            }
            self.gauge(&s);
            lease?
        };
        self.events.lost(key, &lease, reason);
        Some(lease)
    }

    /// A terminal outcome reported by `worker`: it ends the lease only if
    /// `worker` holds it under `token` (anything else is stale, `None`).
    /// With `loss`, the loss is reported once.
    ///
    /// A [`LOSS_BLOCKED`] loss is remembered with the recent commits, under
    /// the same lock that ends the lease (X-lease-report-atomic, closing
    /// WK-10d's window). From the moment this returns, a remote claim of
    /// the key is refused as stored, and so is a late result's lease
    /// ([`restore_if_free`](Self::restore_if_free)). That holds for a claim
    /// already in flight, whose store check ran before the report: its
    /// `checked_at` is older, so the report counts as a commit since. It
    /// stays refused for about [`RECENT_COMMITS`] later commits; by then the
    /// sink's floor-report map, which the server fills right after this,
    /// and then the store hold it. A report the sink doesn't keep (over the
    /// worker's budget, or turned away at the map's cap) is refused only
    /// that long, then can be claimed again, as before this change. Any
    /// outcome carrying the reason counts, `PeerFound` included; the sink
    /// keeps only `Lost`, so a `PeerFound` with it is refused only that
    /// long, which is harmless.
    pub fn report(
        &self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        loss: Option<u8>,
    ) -> Option<Lease> {
        let mut s = self.lock();
        let holds = s
            .table
            .get(key)
            .is_some_and(|l| l.holder == worker && l.token == token);
        if !holds {
            return None;
        }
        let lease = s.table.release(key, token);
        // A loss is terminal. With none, the key was found stored (a
        // re-grant's store check): an accepted batch's commit may be what
        // stored it, and still counts it ([`AuthorityState::settle`]).
        if lease.is_some() && loss.is_some() {
            s.table.forget_accepted(key);
        }
        if lease.is_some() && loss == Some(LOSS_BLOCKED) {
            s.remember_commit(*key);
        }
        self.gauge(&s);
        drop(s);
        if let (Some(lease), Some(reason)) = (&lease, loss) {
            self.events.lost(key, lease, reason);
        }
        lease
    }

    /// A remote worker's report that `key`'s dict is larger than it
    /// fetches. Under one lock, if `worker` holds the key under `token`,
    /// the lease is granted to the built-in worker under a new token,
    /// keeping its cohort, sources and strategy: not a loss, and not a new
    /// harvest. A key handed back before (within [`HANDED_BACK`] keys) is
    /// ended as a loss instead, as [`report`](Self::report) would, so none
    /// goes round twice; so is any key from a worker that has spent its
    /// [`HAND_BACK_ALLOWANCE`] for the window.
    pub fn hand_to_local(
        &self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        now: i64,
    ) -> HandBack {
        self.hand_back(worker, key, token, now, Allowance::Oversize, LOSS_OVERSIZE)
    }

    /// A remote worker's record of `key` that carries a second swarm hash:
    /// handed to the built-in worker as [`hand_to_local`](Self::hand_to_local)
    /// hands a key, counted against [`SWARM_HAND_BACK_ALLOWANCE`]. A key
    /// handed back once already, a key from a worker past that allowance,
    /// or one from the built-in worker, ends with `loss`.
    pub fn hand_swarm_to_local(
        &self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        now: i64,
        loss: u8,
    ) -> HandBack {
        self.hand_back(worker, key, token, now, Allowance::Swarm, loss)
    }

    fn hand_back(
        &self,
        worker: WorkerId,
        key: &InfoHash,
        token: Token,
        now: i64,
        which: Allowance,
        loss: u8,
    ) -> HandBack {
        if worker == WorkerId::LOCAL {
            return match self.report(worker, key, token, Some(loss)) {
                Some(lease) => HandBack::Lost(lease),
                None => HandBack::Stale,
            };
        }
        let mut s = self.lock();
        let holds = s
            .table
            .get(key)
            .is_some_and(|l| l.holder == worker && l.token == token);
        if !holds {
            return HandBack::Stale;
        }
        let allowance = match which {
            Allowance::Oversize => s.hand_back_allowance,
            Allowance::Swarm => SWARM_HAND_BACK_ALLOWANCE,
        };
        let windows = match which {
            Allowance::Oversize => &s.hand_backs,
            Allowance::Swarm => &s.swarm_backs,
        };
        let spent = windows.get(&worker).is_some_and(|&(since, n)| {
            now.saturating_sub(since) < HAND_BACK_WINDOW_SECS && n >= allowance
        });
        if spent || s.handed.0.contains(key) {
            drop(s);
            return match self.report(worker, key, token, Some(loss)) {
                Some(lease) => HandBack::Lost(lease),
                None => HandBack::Stale,
            };
        }
        let Some(lease) = s.table.release(key, token) else {
            return HandBack::Stale;
        };
        let local = s.table.regrant(WorkerId::LOCAL, *key, lease, now);
        let lapsed = |since: i64| now.saturating_sub(since) >= HAND_BACK_WINDOW_SECS;
        // A worker's first hand-back in a window drops every lapsed entry
        // (a lapsed window counts from zero anyway), so the map holds only
        // workers that handed back within the last window, forgotten or
        // not.
        let windows = match which {
            Allowance::Oversize => &mut s.hand_backs,
            Allowance::Swarm => &mut s.swarm_backs,
        };
        if windows.get(&worker).is_none_or(|&(since, _)| lapsed(since)) {
            windows.retain(|_, &mut (since, _)| !lapsed(since));
        }
        let window = windows.entry(worker).or_insert((now, 0));
        window.1 += 1;
        let (set, order) = &mut s.handed;
        set.insert(*key);
        order.push_back(*key);
        while order.len() > HANDED_BACK {
            if let Some(old) = order.pop_front() {
                set.remove(&old);
            }
        }
        let granted = s.table.get(key).copied().unwrap_or(lease);
        self.gauge(&s);
        HandBack::Handed(local, granted)
    }

    /// Lifts [`HAND_BACK_ALLOWANCE`] to `n` (tests only).
    #[cfg(test)]
    pub(crate) fn set_hand_back_allowance(&self, n: usize) {
        self.lock().hand_back_allowance = n;
    }

    /// Ends the leases of workers silent past the TTL, and leases marked
    /// fetched longer than the TTL ago; their keys wait for a re-grant.
    /// Returns how many. The built-in worker never expires.
    ///
    /// A key handed back unfetched counts against its holder's allowance
    /// (a share of its cap per [`RETURN_WINDOW_SECS`]); past it, or past
    /// [`MAX_PENDING`], the key is dropped, reported lost as evicted, and
    /// the holder rests for a lease TTL. The same holds for
    /// [`evict`](Self::evict) and [`reconcile`](Self::reconcile).
    pub fn expire(&self, now: i64) -> usize {
        let mut s = self.lock_at(now);
        s.table.heartbeat(WorkerId::LOCAL, now);
        let expired = s.table.expire(now);
        let n = expired.len();
        let dropped = s.take_back_ended(expired, now);
        self.gauge(&s);
        drop(s);
        if n > 0 {
            self.events.expired(n);
        }
        self.dropped(&dropped);
        n
    }

    /// Ends every lease `worker` holds (revoked or drained); the keys wait
    /// for a re-grant, within its allowance ([`expire`](Self::expire), at
    /// the latest time the authority was given), and its late reports are
    /// stale. Returns how many leases ended.
    pub fn evict(&self, worker: WorkerId) -> usize {
        let mut s = self.lock();
        let now = s.latest;
        let evicted = s.table.evict(worker);
        let n = evicted.len();
        let dropped = s.take_back_ended(evicted, now);
        self.gauge(&s);
        drop(s);
        self.dropped(&dropped);
        n
    }

    /// `worker` gets no new or re-granted keys until `until` (Unix
    /// seconds), or longer if it rests already: a worker that says
    /// `Drained` rests ([`REST_AFTER_DRAIN_SECS`]) before it gets keys
    /// again. The built-in worker never rests.
    pub fn rest(&self, worker: WorkerId, until: i64) {
        if worker == WorkerId::LOCAL {
            return;
        }
        let mut s = self.lock();
        let r = s.returns.entry(worker).or_default();
        r.rest_until = r.rest_until.max(until);
    }

    /// Whether `worker` rests at `now` ([`rest`](Self::rest), or past its
    /// allowance).
    pub fn resting(&self, worker: WorkerId, now: i64) -> bool {
        self.lock().resting(worker, now)
    }

    /// Grants waiting keys, in waiting order (oldest first, except keys
    /// whose check couldn't answer, which wait at the back), to `targets`,
    /// each time to the one
    /// holding the fewest leases, at most `per_target` keys each and never
    /// past a target's lease cap (CLUSTER-02); a key's last holder may take
    /// it back even at its cap, unless it rests. Keys left over keep
    /// waiting, and one no target could take goes to the back. Not a
    /// harvest.
    pub fn regrant_pending(
        &self,
        targets: &[WorkerId],
        per_target: usize,
        now: i64,
    ) -> Vec<(WorkerId, Regranted)> {
        self.regrant_pending_except(targets, per_target, now, &|_, _| false)
    }

    /// [`regrant_pending`](Self::regrant_pending), but a key never goes to
    /// a target `skip` names for it: it waits for another, still counted
    /// against its last holder. `skip` runs under the authority's lock, so
    /// it must be quick and take none of this authority's locks.
    pub fn regrant_pending_except(
        &self,
        targets: &[WorkerId],
        per_target: usize,
        now: i64,
        skip: &dyn Fn(WorkerId, &InfoHash) -> bool,
    ) -> Vec<(WorkerId, Regranted)> {
        let mut s = self.lock_at(now);
        if s.pending.is_empty() || targets.is_empty() || per_target == 0 {
            return Vec::new();
        }
        // Each target's leases and how many more it may take: at most
        // `per_target` now, and never past its cap (CLUSTER-02).
        // A key may go back to the worker that held it even with no room
        // left, unless it rests: its waiting keys already count against its
        // cap, so that changes nothing.
        let mut load: Vec<Load> = targets
            .iter()
            .map(|&w| Load {
                held: s.table.held_by(w),
                worker: w,
                got: Vec::new(),
                room: s.room(w, now),
                resting: s.resting(w, now),
            })
            .collect();
        // A key no target can take now goes to the back, so it never holds
        // up the keys behind it. Each key is looked at once per call, and
        // at most `REGRANT_LOOK` per key the targets may take.
        let mut skipped = Vec::new();
        let mut left = targets
            .len()
            .saturating_mul(per_target)
            .saturating_mul(REGRANT_LOOK)
            .min(s.pending.len());
        while left > 0 {
            // Done once no target can take any key at all.
            if load.iter().all(|t| {
                t.got.len() >= per_target
                    || (t.room == 0 && (t.resting || s.parked_by(t.worker) == 0))
            }) {
                break;
            }
            let Some(key) = s.order.pop_front() else {
                break;
            };
            // A place a key left behind costs nothing against the bound.
            let Some((last, local_only)) = s.pending.get(&key).map(|l| (l.holder, l.local_only()))
            else {
                continue;
            };
            left -= 1;
            let waits = s.table.saved.holds_back(&key);
            let Some(target) = load
                .iter_mut()
                .filter(|t| {
                    t.got.len() < per_target
                        && (t.room > 0 || (t.worker == last && !t.resting))
                        && (!(local_only || waits) || t.worker == WorkerId::LOCAL)
                        && !skip(t.worker, &key)
                })
                .min_by_key(|t| (t.held, t.worker))
            else {
                skipped.push(key);
                continue;
            };
            let Some(lease) = s.unpark(&key) else {
                continue;
            };
            let token = s.table.regrant(target.worker, key, lease, now);
            target.held += 1;
            if target.worker != last {
                target.room = target.room.saturating_sub(1);
            }
            target.got.push((key, token));
        }
        if !s.pending.is_empty() {
            s.order.extend(skipped);
        }
        self.gauge(&s);
        load.into_iter()
            .filter(|t| !t.got.is_empty())
            .map(|t| (t.worker, t.got))
            .collect()
    }

    /// Takes back a re-grant that couldn't be delivered: the key waits
    /// again, at the front. `false` if `token` was no longer current.
    pub fn requeue(&self, key: &InfoHash, token: Token) -> bool {
        self.take_back(key, token, true)
    }

    /// [`requeue`](Self::requeue), but the key waits at the back: one whose
    /// store check couldn't answer goes behind the rest, so a key whose
    /// read keeps failing doesn't stand first in every re-grant (#615's
    /// review).
    pub fn requeue_back(&self, key: &InfoHash, token: Token) -> bool {
        self.take_back(key, token, false)
    }

    fn take_back(&self, key: &InfoHash, token: Token, front: bool) -> bool {
        let mut s = self.lock();
        let Some(lease) = s.table.release(key, token) else {
            return false;
        };
        let dropped = s.park(*key, lease, front);
        self.gauge(&s);
        drop(s);
        self.dropped(dropped.as_slice());
        true
    }

    /// Records that these leases were handed to `worker` on its session
    /// `session` (a grant, a re-grant, or its own claim answered with the
    /// lease), under one lock. Leases `worker` doesn't hold under that
    /// token are left alone. A reconcile on `session` never returns them
    /// (WK-11b): the worker may not have seen them yet.
    pub fn delivered(&self, worker: WorkerId, session: u64, leases: &[(InfoHash, Token)]) {
        if leases.is_empty() {
            return;
        }
        let mut s = self.lock();
        for (key, token) in leases {
            s.table.mark_delivered(worker, key, *token, session);
        }
    }

    /// For each pair of a reconcile's list (WK-11b), whether `worker` holds
    /// that key under that token now, all under one lock. The pairs it
    /// holds stay its own; the others are counted `unknown`, and named
    /// back to it in `Ended` (X-cluster-reconcile-keys-b).
    pub fn held_mask(&self, worker: WorkerId, leases: &[(InfoHash, Token)]) -> Vec<bool> {
        let s = self.lock();
        leases
            .iter()
            .map(|(k, t)| {
                s.table
                    .get(k)
                    .is_some_and(|l| l.holder == worker && l.token == *t)
            })
            .collect()
    }

    /// A reconcile (WK-11b): the leases `worker` holds that its list
    /// (`listed`, from session `session`) left out go back to wait for a
    /// re-grant, as after an expiry: cohort, sources and finder kept, no
    /// loss counted, and their tokens stale from now on (a report or
    /// result under one is late, WK-9). Kept: a lease marked fetched (its
    /// result is in the coordinator's hands), one handed to the worker on
    /// `session` itself (it may still be on its way), and a late result's.
    /// Returns how many went back. The built-in worker is never
    /// reconciled.
    ///
    /// The keys count against the worker's allowance, as an expiry's do
    /// ([`expire`](Self::expire)), at the latest time the authority was
    /// given.
    pub fn reconcile(
        &self,
        worker: WorkerId,
        session: u64,
        listed: &std::collections::HashSet<Token>,
    ) -> usize {
        if worker == WorkerId::LOCAL {
            return 0;
        }
        let mut s = self.lock();
        let now = s.latest;
        // Its restored leases it listed are its own again: from here on
        // they count against its allowance as any lease does.
        for t in listed {
            s.unconfirmed.remove(t);
        }
        let returned = s.table.reconcile(worker, session, listed);
        let n = returned.len();
        let dropped = s.take_back_ended(returned, now);
        self.gauge(&s);
        drop(s);
        self.dropped(&dropped);
        n
    }

    /// Whether `key` is in flight: leased to any worker, or waiting for a
    /// re-grant (late results, plan Q7).
    pub fn in_flight(&self, key: &InfoHash) -> bool {
        let s = self.lock();
        s.table.get(key).is_some() || s.pending.contains_key(key)
    }

    #[cfg(test)]
    fn fetched_marks_for_test(&self) -> usize {
        self.lock().table.fetched.len()
    }

    #[cfg(test)]
    fn delivered_marks_for_test(&self) -> usize {
        self.lock().table.delivered.len()
    }

    #[cfg(test)]
    fn committed_recently_for_test(&self, key: &InfoHash) -> bool {
        self.lock()
            .recent
            .as_ref()
            .is_some_and(|(seqs, _)| seqs.contains_key(key))
    }

    /// (§19.8) From now on, a key whose saved row names an ended lease waits
    /// for that row to be updated before any remote worker gets it. The
    /// caller then saves with [`begin_save`](Self::begin_save) and
    /// [`end_save`](Self::end_save), and updates the rows
    /// [`take_ended`](Self::take_ended) gives. Call it once the saved
    /// leases are restored, before any grant.
    ///
    /// `not_restored`: the saved rows that name a holder whose lease wasn't
    /// restored to it. They still say so, as an ended lease's does.
    pub fn follow_saves(&self, not_restored: &[(InfoHash, Token)]) {
        let mut s = self.lock();
        let last = s.table.last_token();
        s.table.saved.on = true;
        s.table.saved.up_to = last.0;
        for &(key, token) in not_restored {
            let queued = s.table.saved.ended.len() >= SAVED_IDLE;
            s.table.saved.ended.insert(key, (token, queued));
            if queued {
                s.table.saved.todo.push_back(key);
            }
        }
        self.gauge(&s);
    }

    /// [`outstanding_remote`](Self::outstanding_remote), as the rows a save
    /// is about to write.
    pub fn begin_save(&self) -> Vec<Outstanding> {
        let mut s = self.lock();
        let last = s.table.last_token();
        s.table.saved.begin(last);
        outstanding(&s)
    }

    /// The save [`begin_save`](Self::begin_save) began is durable, or
    /// failed and left the rows as they were.
    pub fn end_save(&self, saved: bool) {
        let s = {
            let mut s = self.lock();
            s.table.saved.end(saved);
            s.saves.clone()
        };
        s.todo.notify_one();
        s.free.notify_one();
    }

    /// Up to `max` keys whose saved row may name a lease that has ended,
    /// with that lease's token, to be updated now: whatever holder the row
    /// names goes. None while a save runs.
    pub fn take_ended(&self, max: usize) -> Vec<(InfoHash, Token)> {
        self.lock().table.saved.take(max)
    }

    /// The rows [`take_ended`](Self::take_ended) gave no longer name a
    /// holder, durably (`ok`), or couldn't be updated.
    pub fn ended_saved(&self, rows: &[(InfoHash, Token)], ok: bool) {
        let s = {
            let mut s = self.lock();
            s.table.saved.updated(rows, ok);
            s.saves.clone()
        };
        if ok {
            s.free.notify_one();
        }
    }

    /// Ready once [`take_ended`](Self::take_ended) may have rows.
    pub async fn rows_to_update(&self) {
        let todo = self.lock().saves.todo.clone();
        todo.notified().await;
    }

    /// Ready once keys that waited for their saved row may be granted.
    pub async fn keys_freed(&self) {
        let free = self.lock().saves.free.clone();
        free.notified().await;
    }

    /// Ended leases remembered for their saved rows.
    pub fn ended_unsaved(&self) -> usize {
        let s = self.lock();
        s.table.saved.ended.len() + s.table.saved.before.len()
    }

    /// Keys waiting for a re-grant that no remote worker can get yet,
    /// because their saved row isn't updated.
    pub fn regrants_unsaved(&self) -> Vec<InfoHash> {
        let s = self.lock();
        let saved = &s.table.saved;
        (s.pending.keys().copied())
            .filter(|k| saved.holds_back(k))
            .collect()
    }

    /// Every lease a remote worker holds and every key waiting for a
    /// re-grant, for the coordinator's fetch queue (§19.3: outstanding
    /// leases survive restarts), read under one lock into an owned list.
    /// The built-in worker's leases are in its pool's own snapshot.
    /// A held lease comes with its holder and token, so a restart can give
    /// it back to that worker (X-cluster-reconcile-keys); a waiting key
    /// with none.
    pub fn outstanding_remote(&self) -> Vec<Outstanding> {
        outstanding(&self.lock())
    }

    /// Leases held now.
    pub fn len(&self) -> usize {
        self.lock().table.len()
    }

    pub fn is_empty(&self) -> bool {
        self.lock().in_flight() == 0
    }

    /// Keys waiting for a re-grant.
    pub fn pending(&self) -> usize {
        self.lock().pending.len()
    }

    pub fn held_by(&self, worker: WorkerId) -> usize {
        self.lock().table.held_by(worker)
    }

    /// Leases held by each of `workers`, under one lock.
    pub fn held_by_each(&self, workers: &[WorkerId]) -> Vec<usize> {
        let s = self.lock();
        workers.iter().map(|&w| s.table.held_by(w)).collect()
    }
}

/// A remote lease or waiting key to save across a restart
/// ([`LeaseAuthority::outstanding_remote`]): the key, what its lease keeps,
/// and the holder and token if a remote worker holds it.
pub type Outstanding = (InfoHash, RestoredLease, Option<(WorkerId, Token)>);

/// What a lease keeps across a restart or a re-grant.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RestoredLease {
    pub cohort: i64,
    pub source: SourceId,
    pub sources: u64,
    pub strategy: u8,
    pub discovered_at: i64,
}

impl From<Lease> for RestoredLease {
    fn from(l: Lease) -> RestoredLease {
        RestoredLease {
            cohort: l.cohort,
            source: l.source,
            sources: l.sources,
            strategy: l.strategy,
            discovered_at: l.discovered_at,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: WorkerId = WorkerId(1);
    const B: WorkerId = WorkerId(2);

    fn src(n: u8) -> SourceId {
        SourceId::new(n).unwrap()
    }

    fn claim(n: u8, source: u8) -> Claim {
        Claim {
            key: InfoHash([n; 20]),
            source: src(source),
            strategy: 1,
            at: 7_200 + 5,
        }
    }

    #[test]
    fn first_claim_wins_and_later_ones_merge_their_source() {
        let mut t = LeaseTable::new(1, 600);
        let Claimed::Granted(token) = t.claim(A, claim(1, 0), 0) else {
            panic!("granted")
        };
        assert_eq!(
            t.claim(B, claim(1, 3), 1),
            Claimed::Held { holder: A, token }
        );
        let lease = t.get(&InfoHash([1; 20])).unwrap();
        assert_eq!((lease.cohort, lease.sources), (2, 0b1001));
        assert_eq!(
            t.release(&InfoHash([1; 20]), token).unwrap().sources,
            0b1001
        );
        assert!(t.is_empty());
    }

    #[test]
    fn stale_tokens_change_nothing() {
        let mut t = LeaseTable::new(1, 600);
        let key = InfoHash([1; 20]);
        let Claimed::Granted(old) = t.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(t.release(&key, old).is_some());
        assert!(t.release(&key, old).is_none(), "released twice");
        let Claimed::Granted(new) = t.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert_ne!(old, new);
        assert!(t.release(&key, old).is_none(), "an old token");
        assert!(t.is_current(&key, new));
    }

    #[test]
    fn silent_workers_lose_their_leases_to_regrant() {
        let mut t = LeaseTable::new(1, 600);
        let Claimed::Granted(a_token) = t.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        t.claim(B, claim(2, 0), 0);
        t.heartbeat(B, 500);
        assert!(t.expire(600).is_empty(), "at the TTL, still alive");
        let expired = t.expire(601);
        assert_eq!(expired.len(), 1);
        let (key, lease) = expired[0];
        assert_eq!(lease.holder, A);
        let b_token = t.regrant(B, key, lease, 601);
        // The old holder's late report is ignored; the new one counts.
        assert!(t.release(&key, a_token).is_none());
        assert_eq!(t.get(&key).unwrap().cohort, 2, "cohort kept");
        assert!(t.release(&key, b_token).is_some());
    }

    #[test]
    fn eviction_returns_only_that_workers_leases() {
        let mut t = LeaseTable::new(1, 600);
        let Claimed::Granted(a_token) = t.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        t.claim(B, claim(2, 0), 0);
        let evicted = t.evict(A);
        assert_eq!(evicted.len(), 1);
        assert_eq!(evicted[0].0, InfoHash([1; 20]));
        assert!(t.release(&InfoHash([1; 20]), a_token).is_none());
        assert_eq!((t.len(), t.held_by(A), t.held_by(B)), (1, 0, 1));
        assert!(t.evict(A).is_empty());
    }

    #[test]
    fn tokens_carry_the_epoch() {
        let mut before = LeaseTable::new(100, 600);
        let mut after = LeaseTable::new(101, 600);
        let Claimed::Granted(a) = before.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        let Claimed::Granted(b) = after.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert_ne!(a, b);
        assert_eq!(b.0 >> 32, 101);
    }

    #[derive(Default)]
    struct Counted {
        harvested: std::sync::atomic::AtomicUsize,
        lost: std::sync::atomic::AtomicUsize,
        /// Losses reported as evicted (dropped from the waiting queue).
        evicted: std::sync::atomic::AtomicUsize,
        outstanding: std::sync::atomic::AtomicUsize,
        serving: std::sync::atomic::AtomicUsize,
    }

    impl LeaseEvents for Counted {
        fn serving(&self) {
            self.serving
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn harvested(&self, _: &InfoHash, _: &Lease) {
            self.harvested
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
        fn lost(&self, _: &InfoHash, _: &Lease, reason: u8) {
            self.lost.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if reason == LOSS_EVICTED {
                self.evicted
                    .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }
        fn outstanding(&self, n: usize) {
            self.outstanding
                .store(n, std::sync::atomic::Ordering::Relaxed);
        }
    }

    fn counted() -> (LeaseAuthority, Arc<Counted>) {
        let events = Arc::new(Counted::default());
        (LeaseAuthority::new(1, 600, events.clone()), events)
    }

    fn get(a: &std::sync::atomic::AtomicUsize) -> usize {
        a.load(std::sync::atomic::Ordering::Relaxed)
    }

    /// A claim of key `n` from `source` with the local-only strategy
    /// (X-import-verify-refetch: an import's verified dict).
    fn wanted(n: u8, source: u8) -> Claim {
        Claim {
            strategy: LOCAL_ONLY_STRATEGY,
            at: LOCAL_ONLY_COHORT * 3600,
            ..claim(n, source)
        }
    }

    /// A local-only key waiting for a re-grant, and a crawl key beside it:
    /// both held by A, as a lease is before it waits (restored, since a
    /// remote claim can't carry the local-only strategy).
    fn waiting_local_only() -> LeaseAuthority {
        let (a, _) = counted();
        let restored = |strategy, cohort| RestoredLease {
            cohort,
            source: src(0),
            sources: 1,
            strategy,
            discovered_at: 7_200,
        };
        a.restore(
            A,
            InfoHash([1; 20]),
            restored(LOCAL_ONLY_STRATEGY, LOCAL_ONLY_COHORT),
            0,
        );
        // A plugin's own strategy 200, from a real discovery hour: a crawl
        // key like any other.
        a.restore(A, InfoHash([2; 20]), restored(LOCAL_ONLY_STRATEGY, 2), 0);
        assert_eq!(a.evict(A), 2);
        assert_eq!(a.pending(), 2);
        a
    }

    /// The review's I3: a remote worker's claim with the local-only
    /// strategy is leased as an ordinary find, never as local-only.
    #[test]
    fn a_remote_claim_never_makes_a_local_only_lease() {
        let (a, _) = counted();
        assert!(matches!(a.claim(A, wanted(1, 0), 0), Claimed::Granted(_)));
        let lease = a.get(&InfoHash([1; 20])).unwrap();
        assert_eq!((lease.holder, lease.local_only()), (A, false));
        // The built-in worker's own claim keeps it.
        assert!(matches!(
            a.claim(WorkerId::LOCAL, wanted(2, 0), 0),
            Claimed::Granted(_)
        ));
        assert!(a.get(&InfoHash([2; 20])).unwrap().local_only());
        // Its own claim of a plugin's strategy 200 from a real hour isn't.
        assert!(matches!(
            a.claim(
                WorkerId::LOCAL,
                Claim {
                    strategy: LOCAL_ONLY_STRATEGY,
                    ..claim(3, 0)
                },
                0
            ),
            Claimed::Granted(_)
        ));
        assert!(!a.get(&InfoHash([3; 20])).unwrap().local_only());
        // A remote worker's claim of a plugin's strategy 200 keeps it.
        assert!(matches!(
            a.claim(
                A,
                Claim {
                    strategy: LOCAL_ONLY_STRATEGY,
                    ..claim(4, 0)
                },
                0
            ),
            Claimed::Granted(_)
        ));
        let lease = a.get(&InfoHash([4; 20])).unwrap();
        assert_eq!((lease.holder, lease.strategy), (A, LOCAL_ONLY_STRATEGY));
        assert!(!lease.local_only());
    }

    #[test]
    fn a_remote_claim_never_takes_a_waiting_local_only_key() {
        let a = waiting_local_only();
        let key = InfoHash([1; 20]);
        assert!(
            matches!(a.claim(B, claim(1, 0), 1), Claimed::Held { .. }),
            "held, as a key leased here is"
        );
        assert_eq!(a.pending(), 2, "still waiting");
        // The crawl key beside it goes to its claimer as before.
        assert!(matches!(a.claim(B, claim(2, 0), 1), Claimed::Granted(_)));
        // The built-in worker takes it.
        assert!(matches!(
            a.claim(WorkerId::LOCAL, claim(1, 0), 1),
            Claimed::Granted(_)
        ));
        assert_eq!(a.get(&key).unwrap().holder, WorkerId::LOCAL);
        assert_eq!(a.pending(), 0);
    }

    #[test]
    fn a_regrant_never_gives_a_local_only_key_to_a_remote_worker() {
        let a = waiting_local_only();
        let out = a.regrant_pending(&[B], 10, 1);
        let got: Vec<InfoHash> = out
            .iter()
            .flat_map(|(_, k)| k.iter().map(|k| k.0))
            .collect();
        assert_eq!(got, [InfoHash([2; 20])], "only the crawl key");
        assert_eq!(a.pending(), 1);
        let out = a.regrant_pending(&[B, WorkerId::LOCAL], 10, 2);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].0, WorkerId::LOCAL);
        assert_eq!(out[0].1[0].0, InfoHash([1; 20]));
        assert_eq!(a.pending(), 0);
    }

    /// A remote worker's claim of a key waiting for a re-grant adds the
    /// coordinator's own source for remote finds, whatever id it names.
    #[test]
    fn a_remote_claim_of_a_waiting_key_adds_the_coordinators_source() {
        let a = LeaseAuthority::new(1, 10, Arc::new(NoEvents));
        a.set_remote_source(src(3));
        for n in 0..lodestar_store::MAX_SOURCES {
            let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, claim(n, 0), 0) else {
                panic!("granted")
            };
            let key = InfoHash([n; 20]);
            assert!(a.requeue(&key, t));
            assert!(matches!(a.claim(A, claim(n, n), 1), Claimed::Granted(_)));
            assert_eq!(a.get(&key).unwrap().sources, 0b1001, "id {n}");
        }
    }

    #[test]
    fn a_pending_key_is_taken_over_by_a_claim_without_a_new_harvest() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(old) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert_eq!(a.evict(A), 1);
        assert_eq!((a.len(), a.pending(), get(&ev.outstanding)), (0, 1, 1));
        // Another worker finds it again: a re-grant, not a second harvest.
        let Claimed::Granted(new) = a.claim(WorkerId::LOCAL, claim(1, 2), 1) else {
            panic!()
        };
        assert_ne!(old, new);
        assert_eq!(get(&ev.harvested), 1);
        let lease = a.get(&key).unwrap();
        assert_eq!(
            (lease.holder, lease.sources, lease.cohort),
            (WorkerId::LOCAL, 0b101, 2)
        );
        assert_eq!(a.pending(), 0);
        assert!(
            a.regrant_pending(&[B], 10, 2).is_empty(),
            "nothing left to re-grant"
        );
        assert!(a.report(A, &key, old, Some(1)).is_none(), "stale");
        assert!(a.lost(&key, new, 1).is_some());
        assert_eq!((get(&ev.lost), get(&ev.outstanding)), (1, 0));
    }

    #[test]
    fn a_fetched_lease_lasts_until_its_commit_or_expiry() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        // `Fetched` only checks the lease; it stays for the commit.
        assert!(a.held(A, &key, t).is_some());
        assert!(a.held(B, &key, t).is_none());
        assert!(a.current(&key, t).is_some());
        // A commit for another worker, with the right token, is refused;
        // the holder's ends it once.
        assert!(a.commit(B, &key, t).is_none());
        assert!(a.commit(A, &key, t).is_some());
        assert!(a.commit(A, &key, t).is_none());

        // Fetched, then silent with no commit: expired and re-issued.
        let Claimed::Granted(t) = a.claim(A, claim(2, 0), 0) else {
            panic!()
        };
        let key = InfoHash([2; 20]);
        assert!(a.held(A, &key, t).is_some());
        assert_eq!(a.expire(601), 1);
        let out = a.regrant_pending(&[B], 10, 601);
        let new = out[0].1[0].1;
        assert_ne!(new, t);
        // A late commit or report under the old token is refused.
        assert!(a.release(&key, t).is_none());
        assert!(a.report(A, &key, t, Some(1)).is_none());
        assert!(a.held(A, &key, t).is_none());
        assert!(a.release(&key, new).is_some());
        assert_eq!((get(&ev.harvested), get(&ev.lost)), (2, 0));
    }

    /// #615's review: a key whose store check couldn't answer goes back
    /// behind the others; one whose delivery failed goes back in front.
    #[test]
    fn an_unknown_key_waits_behind_the_rest() {
        let (a, _) = counted();
        for n in 1..=3 {
            a.claim(A, claim(n, 0), 0);
        }
        a.evict(A);
        let out = a.regrant_pending(&[B], 3, 1);
        let keys = &out[0].1;
        assert_eq!(keys.len(), 3);
        let (first, t1) = keys[0];
        let (second, t2) = keys[1];
        let (third, t3) = keys[2];
        // The first unknown: behind. The second failed delivery: in front.
        assert!(a.requeue_back(&first, t1));
        assert!(a.requeue(&second, t2));
        assert!(a.requeue_back(&third, t3));
        let order: Vec<InfoHash> = (0..3)
            .map(|_| a.regrant_pending(&[B], 1, 2)[0].1[0].0)
            .collect();
        assert_eq!(order, vec![second, first, third]);
        // A stale token takes nothing back.
        assert!(!a.requeue_back(&first, t1));
    }

    #[test]
    fn the_built_in_worker_never_expires() {
        let (a, _) = counted();
        a.claim(WorkerId::LOCAL, claim(1, 0), 0);
        a.claim(A, claim(2, 0), 0);
        assert_eq!(a.expire(10_000), 1);
        assert_eq!(a.get(&InfoHash([1; 20])).unwrap().holder, WorkerId::LOCAL);
        assert_eq!(a.pending(), 1);
    }

    #[test]
    fn regrants_go_to_the_least_loaded_and_can_be_taken_back() {
        let (a, ev) = counted();
        for n in 1..=4 {
            a.claim(A, claim(n, 0), 0);
        }
        a.claim(B, claim(9, 0), 0);
        a.evict(A);
        let c = WorkerId(3);
        let out = a.regrant_pending(&[B, c], 3, 1);
        let got: HashMap<WorkerId, usize> = out.iter().map(|(w, k)| (*w, k.len())).collect();
        // c starts empty, so it takes the first two; then they're level and
        // the lower id goes first, up to the cap.
        assert_eq!(got[&c], 2);
        assert_eq!(got[&B], 2);
        assert_eq!(a.pending(), 0);
        let (w, keys) = &out[0];
        let (key, token) = keys[0];
        assert!(a.requeue(&key, token));
        assert!(!a.requeue(&key, token), "already taken back");
        assert_eq!(a.held_by(*w), keys.len() - 1 + usize::from(*w == B));
        assert_eq!(a.pending(), 1);
        assert_eq!(get(&ev.harvested), 5);
        assert_eq!(get(&ev.outstanding), 5);
    }

    /// A remote worker's report that a key is too large for it hands the
    /// key to the built-in worker under a new token, keeping its lease's
    /// cohort and sources, not as a loss; only from the holder, and only
    /// once per key: the second time it's a loss.
    #[test]
    fn an_oversize_key_is_handed_to_the_built_in_worker_once() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        let before = a.get(&key).unwrap();
        assert_eq!(
            a.hand_to_local(B, &key, t, 1),
            HandBack::Stale,
            "not the holder"
        );
        assert_eq!(
            a.hand_to_local(A, &key, Token(t.0 + 1), 1),
            HandBack::Stale,
            "a stale token"
        );
        let HandBack::Handed(local, lease) = a.hand_to_local(A, &key, t, 1) else {
            panic!("handed")
        };
        assert_ne!(local, t);
        assert_eq!(lease.holder, WorkerId::LOCAL);
        assert_eq!(
            (lease.source, lease.sources),
            (before.source, before.sources)
        );
        assert_eq!(
            a.current(&key, local).map(|l| l.holder),
            Some(WorkerId::LOCAL)
        );
        assert_eq!(get(&ev.lost), 0, "not a loss");
        assert_eq!(a.held_by(A), 0);
        // The built-in worker's own oversize report is a loss as ever.
        assert!(matches!(
            a.hand_to_local(WorkerId::LOCAL, &key, local, 2),
            HandBack::Lost(_)
        ));
        assert_eq!(get(&ev.lost), 1);
        // Found again and given to a remote worker, it isn't handed back a
        // second time.
        let Claimed::Granted(t2) = a.claim(A, claim(1, 0), 3) else {
            panic!()
        };
        assert!(matches!(a.hand_to_local(A, &key, t2, 4), HandBack::Lost(_)));
        assert_eq!(get(&ev.lost), 2);
    }

    /// The keys remembered as handed back are bounded: past
    /// [`HANDED_BACK`], the oldest can be handed back again.
    #[test]
    fn the_keys_handed_back_are_bounded() {
        let (a, _) = counted();
        a.set_hand_back_allowance(usize::MAX);
        let key = |n: u32| {
            let mut k = [0u8; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            InfoHash(k)
        };
        for n in 0..=HANDED_BACK as u32 {
            let mut c = claim(1, 0);
            c.key = key(n);
            let Claimed::Granted(t) = a.claim(A, c, 0) else {
                panic!()
            };
            assert!(matches!(
                a.hand_to_local(A, &key(n), t, 0),
                HandBack::Handed(..)
            ));
        }
        let s = a.lock();
        assert_eq!(s.handed.0.len(), HANDED_BACK);
        assert!(!s.handed.0.contains(&key(0)), "the oldest went first");
    }

    /// A remote worker hands back at most [`HAND_BACK_ALLOWANCE`] keys per
    /// [`HAND_BACK_WINDOW_SECS`]; past it its reports are losses, and the
    /// allowance comes back with the next window. Another worker's is its
    /// own.
    #[test]
    fn hand_backs_keep_to_a_per_worker_allowance() {
        let (a, ev) = counted();
        let key = |w: u8, n: u32| {
            let mut k = [w; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            InfoHash(k)
        };
        let hand = |w: WorkerId, k: InfoHash, at: i64| {
            let mut c = claim(1, 0);
            c.key = k;
            let Claimed::Granted(t) = a.claim(w, c, at) else {
                panic!("granted")
            };
            a.hand_to_local(w, &k, t, at)
        };
        for n in 0..HAND_BACK_ALLOWANCE as u32 {
            assert!(matches!(hand(A, key(1, n), 10), HandBack::Handed(..)));
        }
        assert_eq!(get(&ev.lost), 0);
        let over = key(1, u32::MAX);
        assert!(matches!(hand(A, over, 10), HandBack::Lost(_)));
        assert_eq!(get(&ev.lost), 1);
        assert!(!a.in_flight(&over), "lost, not handed or parked");
        // Another worker's allowance is its own.
        assert!(matches!(hand(B, key(2, 0), 10), HandBack::Handed(..)));
        // Still spent just before the window ends, back once it has.
        let last = 10 + HAND_BACK_WINDOW_SECS - 1;
        assert!(matches!(hand(A, key(1, 1 << 20), last), HandBack::Lost(_)));
        let next = 10 + HAND_BACK_WINDOW_SECS;
        for n in 0..HAND_BACK_ALLOWANCE as u32 {
            assert!(matches!(hand(A, key(3, n), next), HandBack::Handed(..)));
        }
        assert!(matches!(hand(A, key(3, u32::MAX), next), HandBack::Lost(_)));
        // B's window lapsed with no hand-back since: its entry went when A
        // started a new one, so the map holds only recent hand-backers.
        let held: Vec<WorkerId> = a.lock().hand_backs.keys().copied().collect();
        assert_eq!(held, vec![A]);
    }

    /// Keys whose record carries a second swarm hash are handed back under
    /// their own per-worker allowance, apart from oversize keys: spending
    /// one leaves the other whole. Past it, or a second time for one key,
    /// the key ends with the loss the caller names. Remote claims are
    /// denied while the built-in worker holds a handed key.
    #[test]
    fn swarm_hand_backs_keep_to_their_own_allowance() {
        let (a, ev) = counted();
        let key = |w: u8, n: u32| {
            let mut k = [w; 20];
            k[..4].copy_from_slice(&n.to_be_bytes());
            InfoHash(k)
        };
        let lease = |w: WorkerId, k: InfoHash| {
            let mut c = claim(1, 0);
            c.key = k;
            let Claimed::Granted(t) = a.claim(w, c, 10) else {
                panic!("granted")
            };
            t
        };
        const LOSS: u8 = 8;
        for n in 0..SWARM_HAND_BACK_ALLOWANCE as u32 {
            let k = key(1, n);
            let t = lease(A, k);
            assert!(matches!(
                a.hand_swarm_to_local(A, &k, t, 10, LOSS),
                HandBack::Handed(..)
            ));
        }
        assert_eq!(get(&ev.lost), 0);
        let first = key(1, 0);
        assert_eq!(a.get(&first).unwrap().holder, WorkerId::LOCAL);
        let mut c = claim(1, 0);
        c.key = first;
        assert!(!matches!(a.claim(B, c, 10), Claimed::Granted(_)));
        let over = key(1, u32::MAX);
        let t = lease(A, over);
        let HandBack::Lost(_) = a.hand_swarm_to_local(A, &over, t, 10, LOSS) else {
            panic!("past the allowance")
        };
        assert_eq!(get(&ev.lost), 1);
        assert!(!a.in_flight(&over));
        // The oversize allowance is whole.
        let big = key(2, 0);
        let t = lease(A, big);
        assert!(matches!(
            a.hand_to_local(A, &big, t, 10),
            HandBack::Handed(..)
        ));
        // A key handed back once ends with the caller's loss the second time.
        let again = key(3, 0);
        let t = lease(B, again);
        assert!(matches!(
            a.hand_swarm_to_local(B, &again, t, 10, LOSS),
            HandBack::Handed(..)
        ));
        let local = a.get(&again).unwrap().token;
        assert!(a.lost(&again, local, 1).is_some());
        let t = lease(B, again);
        assert!(matches!(
            a.hand_swarm_to_local(B, &again, t, 10, LOSS),
            HandBack::Lost(_)
        ));
    }

    #[test]
    fn a_regrant_never_goes_to_a_skipped_target() {
        let (a, _) = counted();
        a.claim(A, claim(1, 0), 0);
        a.claim(A, claim(2, 0), 0);
        a.claim(B, claim(9, 0), 0);
        a.evict(A);
        let first = InfoHash([1; 20]);
        let skip = |w: WorkerId, k: &InfoHash| w == B && *k == first;
        let out = a.regrant_pending_except(&[B], 3, 1, &skip);
        let keys: Vec<InfoHash> = out
            .iter()
            .flat_map(|(_, ks)| ks.iter().map(|&(k, _)| k))
            .collect();
        assert_eq!(keys, vec![InfoHash([2; 20])]);
        // It waits, still counted against the worker that held it last.
        assert_eq!(a.pending(), 1);
        assert_eq!(a.lock().parked_by(A), 1);
        assert_eq!(a.lock().parked_by(B), 0);
        // Not skipped, it goes.
        let out = a.regrant_pending(&[B], 3, 2);
        assert_eq!(out[0].1[0].0, first);
        assert_eq!(a.pending(), 0);
    }

    #[test]
    fn reports_count_only_from_the_holder() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(a.report(B, &key, t, Some(1)).is_none());
        assert!(a.report(A, &key, Token(t.0 + 1), Some(1)).is_none());
        assert!(a.report(A, &key, t, None).is_some());
        assert_eq!(get(&ev.lost), 0, "fetched isn't a loss");
        let one = |n: usize| move |_: usize| n;
        let batch = a.claim_batch(B, &[claim(1, 0), claim(1, 1), claim(2, 0)], 1, None, None);
        let granted = |b: &BatchAnswer| {
            matches!(
                b,
                BatchAnswer::Claimed {
                    claimed: Claimed::Granted(_),
                    harvested: true
                }
            )
        };
        assert!(granted(&batch[0]));
        assert!(matches!(
            batch[1],
            BatchAnswer::Claimed {
                claimed: Claimed::Held { holder: B, .. },
                harvested: false
            }
        ));
        assert!(granted(&batch[2]));
        assert_eq!(get(&ev.harvested), 3);
        // Admission counts only keys that would get a new lease: the held
        // keys still merge their source.
        let asked = std::sync::atomic::AtomicUsize::new(0);
        let admit = |n: usize| {
            asked.store(n, std::sync::atomic::Ordering::Relaxed);
            1
        };
        let batch = a.claim_batch(
            B,
            &[claim(1, 3), claim(5, 0), claim(6, 0)],
            2,
            Some(&admit),
            None,
        );
        assert_eq!(get(&asked), 2);
        assert!(matches!(
            batch[0],
            BatchAnswer::Claimed {
                claimed: Claimed::Held { .. },
                ..
            }
        ));
        assert!(granted(&batch[1]));
        assert_eq!(batch[2], BatchAnswer::Busy);
        assert_eq!(a.get(&InfoHash([1; 20])).unwrap().sources, 0b1011);
        assert!(a.get(&InfoHash([6; 20])).is_none());
        let none = one(0);
        assert_eq!(
            a.claim_batch(B, &[claim(7, 0)], 2, Some(&none), None),
            vec![BatchAnswer::Busy]
        );
    }

    #[test]
    fn a_remote_claim_racing_a_commit_is_answered_stored() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, claim(1, 0), 0) else {
            panic!()
        };
        // Before remote workers are allowed nothing is remembered.
        assert!(a.release(&key, t).is_some());
        assert!(matches!(
            a.claim_batch(A, &[claim(1, 0)], 1, None, None)[0],
            BatchAnswer::Claimed {
                harvested: true,
                ..
            }
        ));
        let Some(l) = a.get(&key) else { panic!() };
        assert!(a.release(&key, l.token).is_some());
        a.serve_remote();
        let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, claim(1, 0), 2) else {
            panic!()
        };
        assert!(a.release(&key, t).is_some());
        assert_eq!(
            a.claim_batch(A, &[claim(1, 0)], 3, None, Some(a.commit_seq())),
            vec![BatchAnswer::Committed]
        );
        // The built-in worker's own path is untouched (its have-filter
        // already knows the key).
        assert!(matches!(
            a.claim(WorkerId::LOCAL, claim(1, 0), 3),
            Claimed::Granted(_)
        ));
        assert_eq!(get(&ev.harvested), 4);
        assert!(a.held(WorkerId::LOCAL, &key, Token(0)).is_none());
        assert_eq!(a.ttl_secs(), 600);

        // More commits since the store check than are remembered: no new
        // lease, whatever the key, until the worker claims again.
        let seq = a.commit_seq();
        for n in 0..=RECENT_COMMITS {
            let c = Claim {
                key: InfoHash({
                    let mut k = [9; 20];
                    k[..8].copy_from_slice(&(n as u64).to_le_bytes());
                    k
                }),
                ..claim(9, 0)
            };
            let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, c, 4) else {
                panic!()
            };
            assert!(a.release(&c.key, t).is_some());
        }
        assert_eq!(
            a.claim_batch(A, &[claim(30, 0)], 5, None, Some(seq)),
            vec![BatchAnswer::Busy]
        );
        assert!(matches!(
            a.claim_batch(A, &[claim(30, 0)], 5, None, Some(a.commit_seq()))[0],
            BatchAnswer::Claimed {
                harvested: true,
                ..
            }
        ));
    }

    /// A key committed again takes a new slot in the recent commits: the
    /// entry of its first commit, evicted later, never evicts it (WK-9,
    /// from WK-0's review). Before, a re-commit kept only its first slot,
    /// so a claim racing the second commit could be granted and harvested
    /// again once the first slot rolled over.
    #[test]
    fn a_re_commit_keeps_its_place_in_the_recent_commits() {
        let (a, _) = counted();
        a.serve_remote();
        let key = |n: u64| {
            let mut k = [7; 20];
            k[..8].copy_from_slice(&n.to_le_bytes());
            InfoHash(k)
        };
        let commit = |k: InfoHash| {
            let c = Claim {
                key: k,
                ..claim(1, 0)
            };
            let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, c, 1) else {
                panic!()
            };
            assert!(a.release(&k, t).is_some());
        };
        let first = InfoHash([1; 20]);
        commit(first);
        for n in 0..(RECENT_COMMITS as u64 - 1) {
            commit(key(n));
        }
        // Committed again (a late result, say), then one more commit pushes
        // its first slot out.
        commit(first);
        let seq = a.commit_seq();
        commit(key(u64::MAX));
        assert_eq!(
            a.claim_batch(A, &[claim(1, 0)], 2, None, Some(seq)),
            vec![BatchAnswer::Committed],
            "remembered by its second commit"
        );
        assert!(!a.in_flight(&first));
    }

    /// A late result's lease is taken only for a key that is neither held
    /// nor waiting, in one step: never over a waiting key's lease, and only
    /// once however often it's asked.
    #[test]
    fn a_restore_if_free_never_takes_a_key_in_flight() {
        let (a, ev) = counted();
        let lease = RestoredLease {
            cohort: 2,
            source: src(1),
            sources: 2,
            strategy: 0,
            discovered_at: 7_200,
        };
        let key = InfoHash([3; 20]);
        let Claimed::Granted(_) = a.claim(B, claim(3, 1), 0) else {
            panic!()
        };
        assert_eq!(
            a.restore_if_free(A, key, lease, 1, a.commit_seq()),
            None,
            "held"
        );
        assert_eq!(a.evict(B), 1);
        assert_eq!(
            a.restore_if_free(A, key, lease, 1, a.commit_seq()),
            None,
            "waiting"
        );
        assert_eq!(a.pending(), 1, "the waiting lease is untouched");
        let free = InfoHash([4; 20]);
        let t = a
            .restore_if_free(A, free, lease, 1, a.commit_seq())
            .unwrap();
        assert_eq!(
            a.restore_if_free(A, free, lease, 1, a.commit_seq()),
            None,
            "only once"
        );
        assert_eq!(a.held(A, &free, t).unwrap().cohort, 2);
        assert_eq!(get(&ev.harvested), 1, "a restore is never a harvest");
    }

    /// The interleaving the late-result path must survive (WK-9), injected
    /// step by step: the intake finds the key free, then the server's tick
    /// expires another worker's lease on it (it waits for a re-grant, still
    /// in flight, harvested once and with no outcome yet), then the intake
    /// leases it. The old check-then-`restore` takes the waiting key over,
    /// so the waiting lease vanishes without an outcome and the late
    /// result's correction is counted against a key that never ended;
    /// `restore_if_free` refuses, and the waiting key keeps its lease.
    #[test]
    fn a_late_lease_never_takes_over_a_key_expired_in_between() {
        let lease = RestoredLease {
            cohort: 2,
            source: src(1),
            sources: 2,
            strategy: 0,
            discovered_at: 7_200,
        };
        let key = InfoHash([5; 20]);
        let run = |atomic: bool| {
            let (a, _) = counted();
            // 1. The intake's check: free. 2. Another worker claims it.
            // 3. That worker goes silent and its lease expires: the key
            // waits. 4. The intake leases the key it found free.
            let free_at_check = !a.in_flight(&key);
            let Claimed::Granted(_) = a.claim(B, claim(5, 1), 0) else {
                panic!()
            };
            assert_eq!(a.expire(10_000), 1, "B went silent: the key waits");
            assert!(free_at_check);
            let leased = if atomic {
                a.restore_if_free(A, key, lease, 10_000, 0).is_some()
            } else {
                a.restore(A, key, lease, 10_000);
                true
            };
            (leased, a.pending())
        };
        // The old path: leased, and the waiting lease is gone (no outcome).
        assert_eq!(run(false), (true, 0));
        // The atomic path: refused, and the key still waits for a re-grant.
        assert_eq!(run(true), (false, 1));
    }

    /// A key granted, harvested and committed between the late-result
    /// intake's store check and its lease (WK-9, from the security review):
    /// injected step by step. The commit is remembered, so the lease is
    /// refused and nothing is restored or corrected.
    #[test]
    fn a_late_lease_never_follows_a_commit_since_the_check() {
        let (a, ev) = counted();
        a.serve_remote();
        let lease = RestoredLease {
            cohort: 2,
            source: src(1),
            sources: 2,
            strategy: 0,
            discovered_at: 7_200,
        };
        let key = InfoHash([6; 20]);
        // 1. The intake's checks: not stored, not in flight.
        assert!(!a.in_flight(&key));
        // 2. Another worker is granted it (a harvest) and commits it.
        let Claimed::Granted(t) = a.claim(B, claim(6, 1), 0) else {
            panic!()
        };
        assert!(a.commit(B, &key, t).is_some());
        // 3. The intake's lease: refused.
        assert_eq!(a.restore_if_free(A, key, lease, 1, a.commit_seq()), None);
        assert!(!a.in_flight(&key));
        assert_eq!(get(&ev.harvested), 1);
    }

    /// X-lease-report-atomic: a floor drop (`LOSS_BLOCKED`) is refused to
    /// every remote claim and late lease as soon as `report` returns. Any
    /// other loss leaves the key free to claim again, as before.
    #[test]
    fn a_blocked_report_refuses_the_key_at_once() {
        let (a, ev) = counted();
        a.serve_remote();
        let (blocked, other) = (InfoHash([5; 20]), InfoHash([6; 20]));
        let Claimed::Granted(t) = a.claim(A, claim(5, 1), 0) else {
            panic!()
        };
        let Claimed::Granted(u) = a.claim(A, claim(6, 1), 0) else {
            panic!()
        };
        let checked_at = a.commit_seq();
        assert!(a.report(A, &blocked, t, Some(LOSS_BLOCKED)).is_some());
        assert!(a.report(A, &other, u, Some(1)).is_some());
        assert_eq!(get(&ev.lost), 2);
        let answers = a.claim_batch(B, &[claim(5, 2), claim(6, 2)], 1, None, Some(checked_at));
        assert_eq!(answers[0], BatchAnswer::Committed, "refused as stored");
        assert!(matches!(
            answers[1],
            BatchAnswer::Claimed {
                claimed: Claimed::Granted(_),
                ..
            }
        ));
        let lease = RestoredLease {
            cohort: 2,
            source: src(1),
            sources: 1,
            strategy: 0,
            discovered_at: 7_200,
        };
        assert_eq!(
            a.restore_if_free(B, blocked, lease, 1, a.commit_seq()),
            None
        );
        // A stale report changes nothing.
        let key = InfoHash([7; 20]);
        let Claimed::Granted(_) = a.claim(A, claim(7, 1), 0) else {
            panic!()
        };
        assert!(a.report(B, &key, Token(1), Some(LOSS_BLOCKED)).is_none());
        assert!(!a.committed_recently_for_test(&key));
    }

    /// X-lease-report-atomic: a claim already waiting when the report lands
    /// (its store check ran before the report, so the store and the sink's
    /// map didn't know the key yet) is refused. Two threads, interleaved by
    /// barriers: the claim's check, then the report, then the claim.
    #[test]
    fn a_claim_waiting_during_a_blocked_report_is_refused() {
        let (a, _) = counted();
        a.serve_remote();
        let a = Arc::new(a);
        let key = InfoHash([5; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(5, 1), 0) else {
            panic!()
        };
        let checked = Arc::new(std::sync::Barrier::new(2));
        let reported = Arc::new(std::sync::Barrier::new(2));
        let claimer = {
            let (a, checked, reported) = (a.clone(), checked.clone(), reported.clone());
            std::thread::spawn(move || {
                // The claim's store check: before the report.
                let checked_at = a.commit_seq();
                checked.wait();
                reported.wait();
                a.claim_batch(B, &[claim(5, 2)], 1, None, Some(checked_at))
            })
        };
        checked.wait();
        assert!(a.report(A, &key, t, Some(LOSS_BLOCKED)).is_some());
        reported.wait();
        assert_eq!(claimer.join().unwrap(), vec![BatchAnswer::Committed]);
        assert!(a.get(&key).is_none(), "no lease");
    }

    /// X-lease-report-atomic: a claimer racing a blocked report on another
    /// thread never gets the key. From a shared start, the claimer claims
    /// again and again until the report has returned, then once more. So
    /// every round has at least one claim after the report (refused, and
    /// asserted); a round whose claimer is already spinning when the report
    /// runs also has claims before it (the key held by A) and around it.
    /// In most rounds the first claim comes after the report. A report
    /// whose refusal isn't taken under the lock that ends the lease lets a
    /// claim in the gap be granted (#647's review).
    #[test]
    fn a_claim_racing_a_blocked_report_never_gets_the_key() {
        use std::sync::atomic::{AtomicBool, Ordering};
        for n in 0..200u32 {
            let (a, _) = counted();
            a.serve_remote();
            let a = Arc::new(a);
            let key = InfoHash([5; 20]);
            let Claimed::Granted(t) = a.claim(A, claim(5, 1), 0) else {
                panic!()
            };
            let checked_at = a.commit_seq();
            let start = Arc::new(std::sync::Barrier::new(2));
            let reported = Arc::new(AtomicBool::new(false));
            let claimer = {
                let (a, start, reported) = (a.clone(), start.clone(), reported.clone());
                std::thread::spawn(move || {
                    start.wait();
                    let mut answers = Vec::new();
                    // Ends one call after the report has returned.
                    loop {
                        let done = reported.load(Ordering::Acquire);
                        let answer = a.claim_batch(B, &[claim(5, 2)], 1, None, Some(checked_at));
                        answers.push(answer[0]);
                        if done {
                            return answers;
                        }
                    }
                })
            };
            start.wait();
            assert!(a.report(A, &key, t, Some(LOSS_BLOCKED)).is_some());
            reported.store(true, Ordering::Release);
            let answers = claimer.join().unwrap();
            for (i, answer) in answers.iter().enumerate() {
                assert!(
                    matches!(
                        answer,
                        BatchAnswer::Committed
                            | BatchAnswer::Claimed {
                                claimed: Claimed::Held { holder: A, .. },
                                ..
                            }
                    ),
                    "round {n}: answer {i} of {}: {answer:?}",
                    answers.len()
                );
            }
            // The last claim came after the report: refused.
            assert_eq!(answers.last(), Some(&BatchAnswer::Committed), "round {n}");
            assert!(a.get(&key).is_none(), "round {n}: no lease after both");
        }
    }

    /// More commits than `RECENT_COMMITS` remembers between the late-result
    /// check and its lease: the key's own commit may have been forgotten,
    /// so the lease is refused, whatever the key (as a remote claim's is).
    #[test]
    fn a_late_lease_is_refused_when_commits_since_were_forgotten() {
        let (a, _) = counted();
        a.serve_remote();
        let lease = RestoredLease {
            cohort: 2,
            source: src(1),
            sources: 2,
            strategy: 0,
            discovered_at: 7_200,
        };
        let key = InfoHash([8; 20]);
        // 1. The intake takes the sequence, then checks the store: free.
        let checked_at = a.commit_seq();
        // 2. The key is granted and committed, then more commits than are
        // remembered push it out.
        let Claimed::Granted(t) = a.claim(B, claim(8, 1), 0) else {
            panic!()
        };
        assert!(a.commit(B, &key, t).is_some());
        for n in 0..RECENT_COMMITS as u64 {
            let mut k = [9; 20];
            k[..8].copy_from_slice(&n.to_le_bytes());
            let c = Claim {
                key: InfoHash(k),
                ..claim(9, 1)
            };
            let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, c, 1) else {
                panic!()
            };
            assert!(a.release(&c.key, t).is_some());
        }
        assert!(!a.committed_recently_for_test(&key), "forgotten");
        // 3. The intake's lease: refused, though the key looks free.
        assert_eq!(a.restore_if_free(A, key, lease, 2, checked_at), None);
        // Taken after the commits, the sequence allows it.
        assert!(
            a.restore_if_free(A, key, lease, 2, a.commit_seq())
                .is_some()
        );
    }

    /// The fetch queue gets remote-held and waiting leases, never the
    /// built-in worker's (they're in its pool's snapshot), with their
    /// cohort and sources kept (WK-9b).
    #[test]
    fn remote_and_waiting_leases_are_listed_for_the_fetch_queue() {
        let (a, _) = counted();
        let Claimed::Granted(_) = a.claim(WorkerId::LOCAL, claim(1, 1), 0) else {
            panic!()
        };
        let Claimed::Granted(_) = a.claim(A, claim(2, 2), 0) else {
            panic!()
        };
        let Claimed::Granted(_) = a.claim(B, claim(3, 3), 0) else {
            panic!()
        };
        assert_eq!(a.evict(B), 1);
        let mut out: Vec<u8> = a
            .outstanding_remote()
            .iter()
            .map(|(k, ..)| k.0[0])
            .collect();
        out.sort_unstable();
        assert_eq!(out, [2, 3], "held by A, and waiting; not the local one");
        let (_, l, held) = a
            .outstanding_remote()
            .into_iter()
            .find(|(k, ..)| k.0[0] == 3)
            .unwrap();
        assert_eq!((l.sources, l.cohort), (1 << 3, (7_200 + 5) / 3600));
        assert_eq!(held, None, "waiting: no holder");
        let (.., held) = a
            .outstanding_remote()
            .into_iter()
            .find(|(k, ..)| k.0[0] == 2)
            .unwrap();
        assert_eq!(held.map(|(w, _)| w), Some(A), "held: its holder");
    }

    /// WK-15: a lease keeps its finder only while no other worker (the
    /// built-in one included) claims the key, held or waiting for a
    /// re-grant; the finder's own claims, and a re-grant without a claim,
    /// keep it. A restored lease has none. Serving remote workers is
    /// reported once.
    #[test]
    fn a_lease_keeps_its_finder_until_another_worker_claims_it() {
        let (a, ev) = counted();
        let finder = |n: u8| a.get(&InfoHash([n; 20])).unwrap().finder;
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        for n in 2..=4 {
            let Claimed::Granted(_) = a.claim(A, claim(n, 0), 0) else {
                panic!()
            };
        }
        // The finder again, alone and in a batch: kept.
        assert_eq!(
            a.claim(A, claim(1, 0), 0),
            Claimed::Held {
                holder: A,
                token: t
            }
        );
        a.claim_batch(A, &[claim(1, 0)], 0, None, None);
        assert_eq!(finder(1), Some(A));
        // The built-in worker on key 1, B in a batch on key 2.
        a.claim(WorkerId::LOCAL, claim(1, 2), 0);
        a.claim_batch(B, &[claim(2, 3)], 0, None, None);
        assert_eq!((finder(1), finder(2), finder(3)), (None, None, Some(A)));
        // Waiting for a re-grant: key 4 claimed by B loses it; key 3,
        // re-granted to B without a claim, keeps A.
        assert_eq!(a.evict(A), 4);
        let Claimed::Granted(_) = a.claim(B, claim(4, 3), 1) else {
            panic!()
        };
        assert_eq!(finder(4), None);
        a.regrant_pending(&[B], 10, 1);
        let three = a.get(&InfoHash([3; 20])).unwrap();
        assert_eq!((three.holder, three.finder), (B, Some(A)));
        // Restored from an earlier run: no finder.
        a.restore(B, InfoHash([9; 20]), RestoredLease::from(three), 1);
        assert_eq!(finder(9), None);
        // Nothing was harvested twice; serving is reported once.
        assert_eq!(get(&ev.harvested), 4);
        a.serve_remote();
        a.serve_remote();
        assert_eq!(get(&ev.serving), 1);
    }

    /// X-wk-fetched-lease: once the holder reports its result `Fetched`
    /// (its batch was accepted), its own claims are answered as committed,
    /// never with the lease, however long the writer takes (here 500 s,
    /// past the worker's 180 s grace): the lease isn't lost and stays for
    /// the commit. Another worker's claim is answered as before.
    #[test]
    fn a_fetched_lease_answers_its_holders_claims_as_committed() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let BatchAnswer::Claimed {
            claimed: Claimed::Granted(t),
            ..
        } = a.claim_batch(A, &[claim(1, 0)], 0, None, None)[0]
        else {
            panic!()
        };
        assert!(
            !matches!(a.fetched(B, &key, t, 1), FetchedReport::Marked(_)),
            "only the holder"
        );
        assert!(
            !matches!(
                a.fetched(A, &key, Token(t.0 + 1), 1),
                FetchedReport::Marked(_)
            ),
            "its token"
        );
        assert!(matches!(a.fetched(A, &key, t, 1), FetchedReport::Marked(_)));
        assert_eq!(
            a.claim_batch(A, &[claim(1, 3)], 500, None, None)[0],
            BatchAnswer::Committed
        );
        let lease = a.get(&key).expect("still leased, for the commit");
        assert_eq!((lease.token, lease.holder), (t, A));
        assert_eq!(lease.sources, 0b1001, "the claim's source joined it");
        assert_eq!(get(&ev.lost), 0);
        assert!(matches!(
            a.claim_batch(B, &[claim(1, 0)], 500, None, None)[0],
            BatchAnswer::Claimed {
                claimed: Claimed::Held { holder: A, token },
                harvested: false,
            } if token == t
        ));
        // The writer's commit ends it, and its mark with it.
        assert!(a.commit(A, &key, t).is_some());
        assert_eq!(a.fetched_marks_for_test(), 0);
    }

    /// A worker that never sends `Fetched` (an older one) gets its lease
    /// back on its own claim, as before.
    #[test]
    fn a_holder_that_never_reports_fetched_gets_its_lease_back() {
        let (a, _) = counted();
        let BatchAnswer::Claimed {
            claimed: Claimed::Granted(t),
            ..
        } = a.claim_batch(A, &[claim(1, 0)], 0, None, None)[0]
        else {
            panic!()
        };
        assert!(matches!(
            a.claim_batch(A, &[claim(1, 0)], 500, None, None)[0],
            BatchAnswer::Claimed {
                claimed: Claimed::Held { holder: A, token },
                ..
            } if token == t
        ));
    }

    const C: WorkerId = WorkerId(3);

    /// Key 1 granted to A, A's batch with its result accepted (marked
    /// fetched), and the lease expired a TTL after the mark: waiting for a
    /// re-grant, its commit not in yet.
    fn expired_accepted(a: &LeaseAuthority) -> (InfoHash, Token) {
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(matches!(
            a.fetched(A, &key, t, 10),
            FetchedReport::Marked(_)
        ));
        a.heartbeat(A, 611);
        assert_eq!(a.expire(611), 1);
        assert_eq!((a.len(), a.pending()), (0, 1));
        (key, t)
    }

    /// X-cluster-funnel-commit (a): the expired lease's accepted batch
    /// commits while its key waits for a re-grant. The commit takes the key
    /// out of flight, once, with its cohort and source, credited to A.
    #[test]
    fn an_accepted_batch_commits_after_its_lease_expired() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        let lease = a.commit(A, &key, t).expect("settled");
        assert_eq!((lease.holder, lease.token), (A, t));
        assert_eq!((lease.cohort, lease.source), (2, src(0)));
        assert_eq!((a.len(), a.pending()), (0, 0));
        assert_eq!(get(&ev.outstanding), 0);
        assert!(a.commit(A, &key, t).is_none(), "once");
        assert!(a.lost(&key, t, 1).is_none());
        assert_eq!((get(&ev.harvested), get(&ev.lost)), (1, 0));
        assert!(!a.in_flight(&key));
    }

    /// (b) Re-granted to B before the commit: A's commit ends B's lease,
    /// once. B holds nothing, its later commit or loss is stale, and
    /// nothing is counted twice.
    #[test]
    fn an_accepted_batch_commits_after_its_key_was_re_granted() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        a.heartbeat(B, 611);
        let granted = a.regrant_pending(&[B], 10, 612);
        let t2 = granted[0].1[0].1;
        assert_eq!((a.held_by(B), get(&ev.outstanding)), (1, 1));
        let lease = a.commit(A, &key, t).expect("settled");
        assert_eq!(lease.holder, A, "credited to the worker that fetched it");
        assert_eq!((a.held_by(B), a.len(), a.pending()), (0, 0, 0));
        assert_eq!(get(&ev.outstanding), 0);
        assert!(a.commit(B, &key, t2).is_none());
        assert!(a.report(B, &key, t2, Some(1)).is_none());
        assert_eq!((get(&ev.harvested), get(&ev.lost)), (1, 0));
    }

    /// (c) Two hops: re-granted to B, whose batch was accepted too and
    /// expired in turn, then to C. A's commit settles it; B's afterwards
    /// is stale.
    #[test]
    fn an_accepted_batch_commits_after_two_hops() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        a.heartbeat(B, 611);
        let t2 = a.regrant_pending(&[B], 10, 612)[0].1[0].1;
        assert!(matches!(
            a.fetched(B, &key, t2, 620),
            FetchedReport::Marked(_)
        ));
        a.heartbeat(B, 1_221);
        assert_eq!(a.expire(1_221), 1);
        a.heartbeat(C, 1_221);
        let t3 = a.regrant_pending(&[C], 10, 1_222)[0].1[0].1;
        assert!(a.commit(A, &key, t).is_some());
        assert_eq!((a.held_by(C), a.len(), a.pending()), (0, 0, 0));
        assert!(a.commit(B, &key, t2).is_none(), "settled once");
        assert!(a.commit(C, &key, t3).is_none());
        assert_eq!((get(&ev.harvested), get(&ev.lost)), (1, 0));
    }

    /// (d) Fencing (§19.8): a token never issued for the key, or the
    /// expired lease's token from another worker, settles nothing.
    #[test]
    fn a_stale_token_that_wasnt_accepted_settles_nothing() {
        let (a, _) = counted();
        let (key, t) = expired_accepted(&a);
        assert!(a.commit(A, &key, Token(t.0 + 99)).is_none(), "a guess");
        assert!(a.commit(B, &key, t).is_none(), "another worker");
        assert!(a.release(&key, t).is_none(), "by token alone");
        assert!(a.commit(A, &InfoHash([2; 20]), t).is_none(), "another key");
        assert_eq!((a.len(), a.pending()), (0, 1), "still waiting");
    }

    /// (e) The key ended in a loss after the expiry (its re-grant's holder
    /// lost it): A's commit then counts nothing, so the key is never
    /// counted twice.
    #[test]
    fn an_accepted_batch_after_its_key_was_lost_counts_nothing() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        a.heartbeat(B, 611);
        let t2 = a.regrant_pending(&[B], 10, 612)[0].1[0].1;
        assert!(a.report(B, &key, t2, Some(1)).is_some());
        assert_eq!(get(&ev.lost), 1);
        assert!(a.commit(A, &key, t).is_none());
        assert_eq!((a.len(), a.pending(), get(&ev.outstanding)), (0, 0, 0));
    }

    /// The narrowing at step 0: a lease that ended silent (its holder
    /// stopped heartbeating, no batch of it accepted) records nothing. Its
    /// holder's late commit stays stale, and the key keeps waiting.
    #[test]
    fn a_silent_lease_that_expired_settles_nothing() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert_eq!(a.expire(700), 1);
        assert!(a.commit(A, &key, t).is_none());
        assert_eq!((a.len(), a.pending(), get(&ev.outstanding)), (0, 1, 1));
    }

    /// (f) The built-in worker's commit path (by token alone) settles
    /// nothing: its leases are never marked fetched, so a stale token there
    /// is another worker's, and fencing holds (§19.8). The fetching
    /// worker's own commit still settles.
    #[test]
    fn the_built_in_workers_commit_path_settles_nothing() {
        let (a, _) = counted();
        let (key, t) = expired_accepted(&a);
        assert!(a.release(&key, t).is_none());
        assert_eq!((a.len(), a.pending()), (0, 1));
        assert!(a.commit(A, &key, t).is_some());
    }

    /// The re-grant's store check finds the row stored before the commit
    /// that stored it ends its lease (the check runs beside the writer):
    /// the re-grant ends, and the accepted batch's commit still counts the
    /// key, once.
    #[test]
    fn a_re_grant_found_stored_before_the_commit_is_still_counted() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        a.heartbeat(B, 611);
        let t2 = a.regrant_pending(&[B], 10, 612)[0].1[0].1;
        assert!(a.report(B, &key, t2, None).is_some(), "found stored");
        assert_eq!((a.len(), a.pending(), get(&ev.outstanding)), (0, 0, 0));
        let lease = a.commit(A, &key, t).expect("counted");
        assert_eq!((lease.holder, lease.cohort), (A, 2));
        assert!(a.commit(A, &key, t).is_none(), "once");
        assert_eq!((get(&ev.harvested), get(&ev.lost)), (1, 0));
    }

    /// The leases remembered per key are capped (the newest kept), and a
    /// fresh harvest of the key forgets them.
    #[test]
    fn ended_accepted_leases_are_capped_and_forgotten() {
        let mut t = LeaseTable::new(1, 600);
        let key = InfoHash([1; 20]);
        let Claimed::Granted(mut tok) = t.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        let mut tokens = Vec::new();
        for hop in 0..=ACCEPTED_HOPS as i64 {
            assert!(t.mark_fetched(A, &key, tok, hop).is_some());
            let (_, lease) = t.end_all(vec![key]).pop().unwrap();
            tokens.push(tok);
            assert!(t.accepted[&key].len() <= ACCEPTED_HOPS);
            tok = t.regrant(A, key, lease, hop);
        }
        assert!(
            !t.ended_accepted(&key, tokens[0], A).is_some(),
            "the oldest went"
        );
        assert!(t.ended_accepted(&key, tokens[ACCEPTED_HOPS], A).is_some());
        assert!(!t.ended_accepted(&key, tokens[ACCEPTED_HOPS], B).is_some());
        // Ended silent: nothing added.
        let before = t.accepted[&key].clone();
        let (_, _) = t.end_all(vec![key]).pop().unwrap();
        assert_eq!(t.accepted[&key], before);
        // A fresh harvest of the key forgets them all.
        assert!(matches!(t.claim(B, claim(1, 0), 99), Claimed::Granted(_)));
        assert!(!t.accepted.contains_key(&key));
    }

    /// The key's re-grant went to the built-in worker, which lost it: a
    /// terminal loss, so the accepted batch's commit counts nothing, and the
    /// key is counted once, as lost.
    #[test]
    fn local_loss_then_accepted_commit_counts_once() {
        let (a, ev) = counted();
        let (key, t) = expired_accepted(&a);
        let local = a.regrant_pending(&[WorkerId::LOCAL], 10, 612)[0].1[0].1;
        assert!(a.lost(&key, local, 1).is_some());
        assert!(a.commit(A, &key, t).is_none());
        assert_eq!((get(&ev.lost), a.len(), a.pending()), (1, 0, 0));
        assert_eq!(get(&ev.outstanding), 0);
    }

    /// Expired past its holder's allowance, an accepted key is dropped and
    /// reported lost: its batch's commit then counts nothing.
    #[test]
    fn dropped_past_allowance_then_accepted_commit_counts_once() {
        let (a, ev) = counted();
        let mut held = Vec::new();
        for n in 1..=2 {
            let Claimed::Granted(t) = a.claim(A, claim(n, 0), 0) else {
                panic!()
            };
            let key = InfoHash([n; 20]);
            assert!(matches!(
                a.fetched(A, &key, t, 10),
                FetchedReport::Marked(_)
            ));
            held.push((key, t));
        }
        a.set_worker_cap(A, Some(1));
        a.heartbeat(A, 611);
        assert_eq!(a.expire(611), 2);
        assert_eq!((a.pending(), get(&ev.lost)), (1, 1), "one dropped");
        let waiting = a.lock().pending.keys().copied().collect::<Vec<_>>();
        let (dropped, t) = held
            .into_iter()
            .find(|(k, _)| !waiting.contains(k))
            .unwrap();
        assert!(a.commit(A, &dropped, t).is_none());
        assert_eq!(get(&ev.lost), 1);
    }

    /// The re-grant's holder commits it itself: a terminal outcome, so the
    /// earlier accepted batch's commit counts nothing more.
    #[test]
    fn a_re_grant_committed_by_its_holder_settles_nothing_later() {
        let (a, _) = counted();
        let (key, t) = expired_accepted(&a);
        a.heartbeat(B, 611);
        let t2 = a.regrant_pending(&[B], 10, 612)[0].1[0].1;
        assert!(a.commit(B, &key, t2).is_some());
        assert!(a.commit(A, &key, t).is_none());
    }

    /// The re-grant went to the built-in worker, which committed it (its
    /// commit path, by token alone): the accepted batch's commit counts
    /// nothing more.
    #[test]
    fn a_re_grant_released_by_the_built_in_worker_settles_nothing_later() {
        let (a, _) = counted();
        let (key, t) = expired_accepted(&a);
        let local = a.regrant_pending(&[WorkerId::LOCAL], 10, 612)[0].1[0].1;
        assert!(a.release(&key, local).is_some());
        assert!(a.commit(A, &key, t).is_none());
    }

    /// A coordinator restart as the pipeline does it (X-cluster-reconcile-
    /// keys): the saved remote leases go back to their holders under their
    /// own tokens first, then waiting keys and the built-in worker's keys
    /// to the built-in worker. One event sink across both runs, so the
    /// funnel spans the restart.
    fn restart(
        old: &LeaseAuthority,
        events: &Arc<Counted>,
        epoch: u32,
        now: i64,
    ) -> (LeaseAuthority, Vec<(InfoHash, Token)>) {
        let a = LeaseAuthority::new(epoch, 600, events.clone());
        let saved = old.outstanding_remote();
        for (k, l, held) in &saved {
            if let Some((w, t)) = held {
                assert!(a.restore_held(*w, *k, *t, *l, now));
            }
        }
        let local = saved
            .iter()
            .filter(|(.., held)| held.is_none())
            .map(|&(k, l, _)| (k, a.restore(WorkerId::LOCAL, k, l, now)))
            .collect();
        (a, local)
    }

    fn shared() -> Arc<Counted> {
        Arc::new(Counted::default())
    }

    /// After a restart, a remote worker's leases are its own again under
    /// the same tokens: its reconcile lists them as held (nothing unknown,
    /// nothing returned), the built-in worker holds none of them, and
    /// nothing counts as harvested again.
    #[test]
    fn a_restart_gives_remote_leases_back_to_their_holders() {
        let ev = shared();
        let old = LeaseAuthority::new(100, 600, ev.clone());
        let Claimed::Granted(t) = old.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        let Claimed::Granted(_) = old.claim(B, claim(2, 0), 0) else {
            panic!()
        };
        assert_eq!(old.evict(B), 1, "waiting");
        let (a, local) = restart(&old, &ev, 200, 50);
        let key = InfoHash([1; 20]);
        assert_eq!(a.held(A, &key, t).map(|l| l.cohort), Some(2));
        assert_eq!(a.held_mask(A, &[(key, t)]), [true], "nothing unknown");
        assert_eq!(a.reconcile(A, 1, &[t].into_iter().collect()), 0);
        assert_eq!(
            local.len(),
            1,
            "the waiting key goes to the built-in worker"
        );
        assert_eq!(local[0].0, InfoHash([2; 20]));
        assert_eq!(a.held_by(WorkerId::LOCAL), 1);
        assert_eq!(get(&ev.harvested), 2, "no harvest again");
        // The holder's commit under its pre-restart token counts once.
        assert!(a.commit(A, &key, t).is_some());
        assert!(a.commit(A, &key, t).is_none());
    }

    /// The holder gets one lease TTL from the restart to come back; silent
    /// past it, its restored leases expire and wait for a re-grant.
    #[test]
    fn a_restored_holder_that_never_comes_back_expires_a_ttl_later() {
        let ev = shared();
        let old = LeaseAuthority::new(100, 600, ev.clone());
        let Claimed::Granted(t) = old.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        let (a, _) = restart(&old, &ev, 200, 5_000);
        assert_eq!(a.expire(5_600), 0, "within its TTL");
        assert_eq!(a.expire(5_601), 1);
        assert_eq!((a.len(), a.pending()), (0, 1));
        assert!(a.commit(A, &InfoHash([1; 20]), t).is_none(), "stale now");
    }

    /// Tokens restored from a later epoch than this run's (a store restored
    /// from a copy) are never issued again: the next token is from a later
    /// epoch still. A restore under its own token comes before any grant.
    #[test]
    fn tokens_issued_after_a_restore_follow_every_restored_epoch() {
        let ev = shared();
        let a = LeaseAuthority::new(100, 600, ev.clone());
        let future = Token((500u64 << 32) | 7);
        let past = Token((50u64 << 32) | 9);
        let l = RestoredLease::from(Lease {
            holder: A,
            token: future,
            cohort: 2,
            source: src(0),
            sources: 1,
            strategy: 1,
            discovered_at: 7_200,
            finder: None,
        });
        assert!(a.restore_held(A, InfoHash([1; 20]), future, l, 0));
        assert!(a.restore_held(B, InfoHash([2; 20]), past, l, 0));
        assert!(!a.restore_held(B, InfoHash([1; 20]), past, l, 0), "leased");
        assert!(!a.restore_held(WorkerId::LOCAL, InfoHash([3; 20]), past, l, 0));
        assert_eq!(a.epoch(), 501);
        let Claimed::Granted(t) = a.claim(C, claim(4, 0), 0) else {
            panic!()
        };
        assert_eq!(t.0 >> 32, 501);
        assert!(
            !a.restore_held(A, InfoHash([5; 20]), Token((900u64 << 32) | 1), l, 0),
            "after a grant: refused"
        );
        let edge = Token(u64::from(u32::MAX) << 32);
        let b = LeaseAuthority::new(100, 600, ev);
        assert!(
            !b.restore_held(A, InfoHash([1; 20]), edge, l, 0),
            "no later epoch"
        );
    }

    /// The vet once the cluster server is built: a holder that doesn't
    /// stand (revoked, unknown, quarantined, being purged) keeps no
    /// restored lease; they wait for a re-grant as keys the built-in worker
    /// held (no loss, no allowance charged, no holder preferred). One that
    /// stands keeps them all, past its cap: the cap holds back its new
    /// grants until it holds fewer, as a lowered cap does.
    #[test]
    fn restored_leases_stay_with_every_holder_that_stands() {
        let ev = shared();
        let old = LeaseAuthority::new(100, 600, ev.clone());
        for n in 1..=3 {
            let Claimed::Granted(_) = old.claim(A, claim(n, 0), 0) else {
                panic!()
            };
        }
        let Claimed::Granted(_) = old.claim(B, claim(9, 0), 0) else {
            panic!()
        };
        let (a, _) = restart(&old, &ev, 200, 10);
        a.set_lease_cap(Some(2));
        let asked = std::sync::Mutex::new(Vec::new());
        let back = a.vet_restored(&|w| {
            asked.lock().unwrap().push(w);
            w != B
        });
        assert_eq!(back, 1, "B's");
        assert_eq!(*asked.lock().unwrap(), [A, B], "once per holder");
        assert_eq!((a.held_by(A), a.held_by(B), a.pending()), (3, 0, 1));
        assert_eq!(get(&ev.lost), 0);
        assert!(!a.lock().parked.contains_key(&B), "no allowance charged");
        // Past its cap: no new key until it holds fewer.
        let answers = a.claim_batch(A, &[claim(5, 0)], 11, None, None);
        assert!(matches!(answers[..], [BatchAnswer::Capped]), "{answers:?}");
        assert_eq!(a.vet_restored(&|_| false), 0, "vetted once");
        // B's key goes to any target, B not preferred.
        a.heartbeat(C, 10);
        let granted = a.regrant_pending(&[C], 10, 11);
        assert_eq!(granted[0].1.len(), 1);
    }

    /// A restored holder that never comes back (down with the host, say)
    /// isn't charged for its restored leases' expiry: past its allowance,
    /// they still all wait, nothing is lost, and it doesn't rest. Once it
    /// has listed them in a reconcile they're its own, and their expiry
    /// counts against it as any lease's does.
    #[test]
    fn restored_leases_charge_their_holder_only_once_it_lists_them() {
        let ev = shared();
        let old = LeaseAuthority::new(100, 600, ev.clone());
        let mut tokens = Vec::new();
        for n in 1..=3 {
            let Claimed::Granted(t) = old.claim(A, claim(n, 0), 0) else {
                panic!()
            };
            tokens.push(t);
        }
        let (a, _) = restart(&old, &ev, 200, 10);
        a.set_lease_cap(Some(1));
        assert_eq!(a.lock().allowance(A), 1);
        assert_eq!(a.expire(611), 3);
        assert_eq!((a.pending(), get(&ev.lost)), (3, 0), "all wait");
        assert!(!a.resting(A, 612));
        // Listed: its own again.
        let (b, _) = restart(&old, &ev, 300, 1_000);
        b.set_lease_cap(Some(1));
        b.heartbeat(A, 1_000);
        assert_eq!(b.reconcile(A, 1, &tokens.iter().copied().collect()), 0);
        b.heartbeat(A, 1_000);
        assert_eq!(b.expire(1_601), 3);
        assert_eq!((b.pending(), get(&ev.lost)), (1, 2), "past its allowance");
        assert!(b.resting(A, 1_602));
    }

    #[derive(Debug, Clone)]
    enum Op {
        Claim(u8, u8),
        Commit(u8, u8),
        Lose(u8, u8),
        Fetched(u8, u8),
        Silence(u8),
        Reconnect(u8),
        Tick(i64),
        Regrant,
        Restart(i8),
    }

    fn op() -> impl proptest::strategy::Strategy<Value = Op> {
        use proptest::prelude::*;
        prop_oneof![
            4 => (0..4u8, 0..6u8).prop_map(|(w, k)| Op::Claim(w, k)),
            2 => (0..4u8, 0..6u8).prop_map(|(w, k)| Op::Commit(w, k)),
            1 => (0..4u8, 0..6u8).prop_map(|(w, k)| Op::Lose(w, k)),
            1 => (0..4u8, 0..6u8).prop_map(|(w, k)| Op::Fetched(w, k)),
            1 => (1..4u8).prop_map(Op::Silence),
            1 => (1..4u8).prop_map(Op::Reconnect),
            2 => (1..900i64).prop_map(Op::Tick),
            1 => Just(Op::Regrant),
            1 => (-1..=1i8).prop_map(Op::Restart),
        ]
    }

    proptest::proptest! {
        /// X-cluster-reconcile-keys: across claims, outcomes, expiries,
        /// re-grants and coordinator restarts (some into an earlier or the
        /// same epoch), no key has two live holders. A worker holds a key
        /// from its grant until its own outcome, or until an expiry ends
        /// its lease (the only takeover §19.8 allows); every such lease is
        /// the coordinator's current one for that worker. And the funnel
        /// balances: harvested = committed + lost + in flight.
        ///
        /// Part b: a silent (cut-off) worker keeps its leases through an
        /// expiry, as a real one does, until it reconnects, lists them, and
        /// drops what the reconcile names ended (`Ended`: listed and not
        /// held). From then on it counts again, and its every lease must be
        /// current.
        #[test]
        fn no_key_has_two_live_holders_across_restarts(
            ops in proptest::collection::vec(op(), 1..80)
        ) {
            let ev = shared();
            let mut epoch = 100u32;
            let mut a = LeaseAuthority::new(epoch, 600, ev.clone());
            let mut now = 0i64;
            let mut silent = HashSet::new();
            let mut held: HashMap<(WorkerId, InfoHash), Token> = HashMap::new();
            let mut committed = 0usize;
            let mut session = 0u64;
            let worker = |w: u8| if w == 0 { WorkerId::LOCAL } else { WorkerId(u32::from(w)) };
            for op in ops {
                match op {
                    Op::Claim(w, k) => {
                        let w = worker(w);
                        if silent.contains(&w) {
                            continue;
                        }
                        if let Claimed::Granted(t) = a.claim(w, claim(k + 1, 0), now) {
                            held.insert((w, InfoHash([k + 1; 20])), t);
                        }
                    }
                    Op::Commit(w, k) | Op::Lose(w, k) | Op::Fetched(w, k) => {
                        let (w, key) = (worker(w), InfoHash([k + 1; 20]));
                        // A cut-off worker's reports don't reach anyone.
                        if silent.contains(&w) {
                            continue;
                        }
                        let Some(&t) = held.get(&(w, key)) else { continue };
                        match op {
                            Op::Commit(..) => {
                                let done = if w == WorkerId::LOCAL {
                                    a.release(&key, t)
                                } else {
                                    a.commit(w, &key, t)
                                };
                                proptest::prop_assert!(done.is_some());
                                committed += 1;
                                held.remove(&(w, key));
                            }
                            Op::Lose(..) => {
                                proptest::prop_assert!(a.lost(&key, t, 1).is_some());
                                held.remove(&(w, key));
                            }
                            _ if w != WorkerId::LOCAL => {
                                a.fetched(w, &key, t, now);
                            }
                            _ => {}
                        }
                    }
                    Op::Silence(w) => {
                        silent.insert(worker(w));
                    }
                    Op::Reconnect(w) => {
                        let w = worker(w);
                        if !silent.remove(&w) {
                            continue;
                        }
                        a.heartbeat(w, now);
                        session += 1;
                        let listed: Vec<(InfoHash, Token)> = held
                            .iter()
                            .filter(|((h, _), _)| *h == w)
                            .map(|(&(_, k), &t)| (k, t))
                            .collect();
                        let mask = a.held_mask(w, &listed);
                        let mut current = HashSet::new();
                        // `Ended`: listed, not held. The worker drops them.
                        for ((k, t), &kept) in listed.iter().zip(&mask) {
                            if kept {
                                current.insert(*t);
                            } else {
                                held.remove(&(w, *k));
                            }
                        }
                        a.reconcile(w, session, &current);
                    }
                    Op::Tick(dt) => {
                        now += dt;
                        for w in 1..4 {
                            if !silent.contains(&worker(w)) {
                                a.heartbeat(worker(w), now);
                            }
                        }
                        a.expire(now);
                        // Ended by an expiry: a connected holder learns at
                        // once and no longer counts; a cut-off one keeps
                        // fetching until its reconnect's `Ended`.
                        held.retain(|&(w, k), t| {
                            silent.contains(&w) || a.held(w, &k, *t).is_some()
                        });
                    }
                    Op::Regrant => {
                        let targets: Vec<WorkerId> =
                            (1..4).map(worker).filter(|w| !silent.contains(w)).collect();
                        for (w, keys) in a.regrant_pending(&targets, 4, now) {
                            for (k, t) in keys {
                                held.insert((w, k), t);
                            }
                        }
                    }
                    Op::Restart(shift) => {
                        epoch = epoch.saturating_add_signed(i32::from(shift));
                        // The built-in worker's own keys come back from its
                        // pool's snapshot, under new tokens.
                        let mine: Vec<(InfoHash, Lease)> = held
                            .iter()
                            .filter(|((w, _), _)| *w == WorkerId::LOCAL)
                            .map(|(&(_, k), _)| (k, a.get(&k).unwrap()))
                            .collect();
                        let (b, local) = restart(&a, &ev, epoch, now);
                        b.vet_restored(&|_| true);
                        held.retain(|(w, _), _| *w != WorkerId::LOCAL);
                        for (k, t) in local {
                            held.insert((WorkerId::LOCAL, k), t);
                        }
                        for (k, l) in mine {
                            let t = b.restore(WorkerId::LOCAL, k, l.into(), now);
                            held.insert((WorkerId::LOCAL, k), t);
                        }
                        a = b;
                    }
                }
                let mut keys = HashSet::new();
                for (&(w, k), &t) in held.iter().filter(|((w, _), _)| !silent.contains(w)) {
                    proptest::prop_assert!(keys.insert(k), "two live holders of {k:?}");
                    proptest::prop_assert!(a.held(w, &k, t).is_some(), "{w:?} lost {k:?}");
                }
                let in_flight = a.len() + a.pending();
                proptest::prop_assert_eq!(
                    get(&ev.harvested),
                    committed + get(&ev.lost) + in_flight
                );
            }
        }
    }

    /// Past [`MAX_PENDING`], an accepted key that expires is dropped and
    /// reported lost: its batch's commit counts nothing.
    #[test]
    fn dropped_past_the_queue_then_accepted_commit_counts_nothing() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(matches!(
            a.fetched(A, &key, t, 10),
            FetchedReport::Marked(_)
        ));
        for i in 0..u32::try_from(MAX_PENDING).unwrap() {
            a.claim(WorkerId::LOCAL, wide(i), 1);
        }
        a.evict(WorkerId::LOCAL);
        assert_eq!(a.pending(), MAX_PENDING);
        a.heartbeat(A, 611);
        assert_eq!(a.expire(611), 1);
        assert_eq!((a.pending(), get(&ev.evicted)), (MAX_PENDING, 1));
        assert!(a.commit(A, &key, t).is_none());
    }

    /// Past [`ACCEPTED_KEYS`] keys, a new key's accepted lease isn't
    /// remembered; a key already remembered still is.
    #[test]
    fn accepted_leases_stop_recording_past_the_key_cap() {
        let mut t = LeaseTable::new(1, 600);
        let end = |t: &mut LeaseTable, c: Claim| {
            let Claimed::Granted(tok) = t.claim(A, c, 0) else {
                panic!()
            };
            assert!(t.mark_fetched(A, &c.key, tok, 0).is_some());
            t.end_all(vec![c.key]).pop().unwrap()
        };
        for i in 0..u32::try_from(ACCEPTED_KEYS).unwrap() {
            end(&mut t, wide(i));
        }
        assert_eq!(t.accepted.len(), ACCEPTED_KEYS);
        let extra = wide(u32::try_from(ACCEPTED_KEYS).unwrap());
        let (_, lease) = end(&mut t, extra);
        assert!(!t.accepted.contains_key(&extra.key), "not recorded");
        assert!(t.ended_accepted(&extra.key, lease.token, A).is_none());
        // A key already remembered gets its next hop recorded.
        let first = wide(0).key;
        let ended = t.accepted[&first][0];
        let tok = t.regrant(A, first, ended, 1);
        assert!(t.mark_fetched(A, &first, tok, 1).is_some());
        let (_, lease) = t.end_all(vec![first]).pop().unwrap();
        assert_eq!(t.accepted[&first].len(), 2);
        assert!(t.ended_accepted(&first, lease.token, A).is_some());
    }

    /// A fetched lease whose commit never comes expires a TTL after the
    /// mark, though its holder still heartbeats; its key waits for a
    /// re-grant like any expired lease, and a late report under the old
    /// token is stale. Ended any other way, the mark goes with the lease.
    #[test]
    fn a_fetched_lease_with_no_commit_expires_a_ttl_after_the_mark() {
        let (a, _) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(matches!(
            a.fetched(A, &key, t, 10),
            FetchedReport::Marked(_)
        ));
        assert!(
            matches!(a.fetched(A, &key, t, 300), FetchedReport::Marked(_)),
            "the first mark counts"
        );
        a.heartbeat(A, 600);
        assert_eq!(a.expire(610), 0, "a TTL after the mark, not before");
        a.heartbeat(A, 611);
        assert_eq!(a.expire(611), 1);
        assert_eq!((a.len(), a.pending()), (0, 1));
        assert_eq!(a.fetched_marks_for_test(), 0);
        // Its accepted batch may still commit, once (X-cluster-funnel-
        // commit); then the old token is stale.
        assert!(a.commit(A, &key, t).is_some(), "the accepted batch commits");
        assert!(a.commit(A, &key, t).is_none(), "the old token is stale");
        // Lost or evicted: the mark goes too.
        let Claimed::Granted(t) = a.claim(A, claim(2, 0), 700) else {
            panic!()
        };
        assert!(matches!(
            a.fetched(A, &InfoHash([2; 20]), t, 700),
            FetchedReport::Marked(_)
        ));
        assert!(a.lost(&InfoHash([2; 20]), t, 1).is_some());
        let Claimed::Granted(t) = a.claim(A, claim(3, 0), 700) else {
            panic!()
        };
        assert!(matches!(
            a.fetched(A, &InfoHash([3; 20]), t, 700),
            FetchedReport::Marked(_)
        ));
        assert_eq!(a.evict(A), 1);
        assert_eq!(a.fetched_marks_for_test(), 0);
    }

    /// A marked lease whose holder is also silent past the TTL expires
    /// once, counted once, not once per reason (X-wk-fetched-lease-nits).
    #[test]
    fn a_marked_lease_of_a_silent_holder_expires_once() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert!(matches!(a.fetched(A, &key, t, 0), FetchedReport::Marked(_)));
        assert_eq!(a.expire(700), 1, "silent and stuck: one expiry");
        assert_eq!((a.len(), a.pending(), get(&ev.lost)), (0, 1, 0));
        assert_eq!(a.fetched_marks_for_test(), 0);
        assert_eq!(a.expire(1_400), 0, "nothing left to expire");
    }

    /// After a marked lease expires, its holder's claim is a re-grant under
    /// a new token, not a denial and not a second harvest.
    #[test]
    fn the_holders_claim_after_a_marked_lease_expires_is_granted_anew() {
        let (a, ev) = counted();
        let key = InfoHash([1; 20]);
        let BatchAnswer::Claimed {
            claimed: Claimed::Granted(t),
            ..
        } = a.claim_batch(A, &[claim(1, 0)], 0, None, None)[0]
        else {
            panic!()
        };
        assert!(matches!(a.fetched(A, &key, t, 0), FetchedReport::Marked(_)));
        a.heartbeat(A, 601);
        assert_eq!(a.expire(601), 1);
        let BatchAnswer::Claimed {
            claimed: Claimed::Granted(new),
            harvested: false,
        } = a.claim_batch(A, &[claim(1, 0)], 602, None, None)[0]
        else {
            panic!("a re-grant")
        };
        assert_ne!(new, t);
        assert_eq!(get(&ev.harvested), 1, "harvested once");
        assert_eq!(a.get(&key).map(|l| (l.holder, l.token)), Some((A, new)));
    }

    /// A `Fetched` report is marked, committed (the commit beat it) or
    /// stale, decided under one lock.
    #[test]
    fn a_fetched_report_is_marked_committed_or_stale() {
        let (a, _) = counted();
        a.serve_remote();
        let key = InfoHash([1; 20]);
        let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
            panic!()
        };
        assert_eq!(a.fetched(A, &key, Token(t.0 + 1), 1), FetchedReport::Stale);
        assert_eq!(a.fetched(B, &key, t, 1), FetchedReport::Stale);
        assert!(matches!(a.fetched(A, &key, t, 1), FetchedReport::Marked(_)));
        assert!(a.commit(A, &key, t).is_some());
        assert_eq!(a.fetched(A, &key, t, 2), FetchedReport::Committed);
        assert_eq!(
            a.fetched(A, &InfoHash([9; 20]), t, 2),
            FetchedReport::Stale,
            "a key this run doesn't know"
        );
        // Leased again since its commit (the built-in worker may), then
        // waiting for a re-grant: the old token's report is stale both ways.
        let Claimed::Granted(_) = a.claim(WorkerId::LOCAL, claim(1, 0), 3) else {
            panic!()
        };
        assert_eq!(a.fetched(A, &key, t, 3), FetchedReport::Stale, "leased");
        assert_eq!(a.evict(WorkerId::LOCAL), 1);
        assert_eq!(a.fetched(A, &key, t, 3), FetchedReport::Stale, "pending");
    }

    fn granted(a: &LeaseAuthority, w: WorkerId, n: u8) -> Token {
        let Claimed::Granted(t) = a.claim(w, claim(n, 0), 0) else {
            panic!("not granted")
        };
        t
    }

    /// A reconcile returns only what the list left out of the worker's own
    /// leases delivered on an earlier session, as an expiry would: waiting
    /// for a re-grant with its cohort kept, no loss counted.
    #[test]
    fn a_reconcile_returns_only_the_workers_unlisted_leases_from_earlier_sessions() {
        let (a, ev) = counted();
        let [k1, k2, k3, k4] = [1, 2, 3, 4].map(|n| InfoHash([n; 20]));
        let t1 = granted(&a, A, 1);
        let t2 = granted(&a, A, 2);
        let t3 = granted(&a, A, 3);
        let tb = granted(&a, B, 4);
        a.delivered(A, 1, &[(k1, t1), (k2, t2), (k3, t3)]);
        // Handed to A again on its session 2 (its own claim answered with
        // the lease): it may still be on its way, so it stays.
        a.delivered(A, 2, &[(k3, t3)]);
        // B's lease, under A's name: no mark, and never A's to return.
        a.delivered(A, 2, &[(k4, tb)]);
        let listed = std::collections::HashSet::from([t1, tb]);
        let cohort = a.get(&k2).unwrap().cohort;
        assert_eq!(a.reconcile(A, 2, &listed), 1);
        assert_eq!(a.get(&k2), None, "returned");
        assert_eq!(a.pending(), 1);
        assert_eq!(a.get(&k1).map(|l| l.token), Some(t1), "listed");
        assert_eq!(a.get(&k3).map(|l| l.token), Some(t3), "this session's");
        assert_eq!(a.get(&k4).map(|l| (l.holder, l.token)), Some((B, tb)));
        // Its old token is stale: a report under it counts nothing.
        assert!(a.report(A, &k2, t2, Some(1)).is_none());
        assert_eq!(get(&ev.lost), 0);
        // Granted again under a new token, cohort kept, not a new harvest.
        let before = get(&ev.harvested);
        let regranted = a.regrant_pending(&[B], 8, 1);
        assert_eq!(regranted.len(), 1);
        let (_, keys) = &regranted[0];
        assert_eq!(keys[0].0, k2);
        assert_ne!(keys[0].1, t2);
        assert_eq!(a.get(&k2).unwrap().cohort, cohort, "cohort kept");
        assert_eq!(get(&ev.harvested), before);
        // The built-in worker is never reconciled.
        let tl = granted(&a, WorkerId::LOCAL, 5);
        assert_eq!(a.reconcile(WorkerId::LOCAL, 9, &Default::default()), 0);
        assert!(a.current(&InfoHash([5; 20]), tl).is_some());
    }

    /// A lease marked fetched (its result is in the coordinator's hands)
    /// and a late result's lease are never returned, listed or not.
    #[test]
    fn a_reconcile_keeps_fetched_and_late_result_leases() {
        let (a, _) = counted();
        a.serve_remote();
        let (k1, k2) = (InfoHash([1; 20]), InfoHash([2; 20]));
        let t1 = granted(&a, A, 1);
        assert!(matches!(a.fetched(A, &k1, t1, 0), FetchedReport::Marked(_)));
        let restored = RestoredLease {
            cohort: 0,
            source: src(0),
            sources: 1,
            strategy: 0,
            discovered_at: 0,
        };
        let seq = a.commit_seq();
        let t2 = a.restore_if_free(A, k2, restored, 0, seq).unwrap();
        // Even a mark from a session can't unpin it.
        a.delivered(A, 1, &[(k2, t2)]);
        assert_eq!(a.reconcile(A, 2, &Default::default()), 0);
        assert!(a.current(&k1, t1).is_some());
        assert!(a.current(&k2, t2).is_some());
    }

    /// The delivery marks end with their lease, however it ends.
    #[test]
    fn delivery_marks_end_with_their_lease() {
        let (a, _) = counted();
        let keys: Vec<InfoHash> = (1..=4).map(|n| InfoHash([n; 20])).collect();
        let tokens: Vec<Token> = (1..=4).map(|n| granted(&a, A, n)).collect();
        let pairs: Vec<(InfoHash, Token)> = keys.iter().copied().zip(tokens.clone()).collect();
        a.delivered(A, 1, &pairs);
        // Another worker's mark, or a stale token's, is never made.
        a.delivered(B, 1, &pairs);
        a.delivered(A, 1, &[(keys[0], Token(tokens[0].0 + 100))]);
        assert_eq!(a.delivered_marks_for_test(), 4);
        assert!(a.commit(A, &keys[0], tokens[0]).is_some());
        assert!(a.report(A, &keys[1], tokens[1], Some(1)).is_some());
        assert_eq!(a.reconcile(A, 2, &[tokens[3]].into()), 1);
        assert_eq!(a.evict(A), 1);
        assert_eq!(a.delivered_marks_for_test(), 0);
        assert_eq!(a.fetched_marks_for_test(), 0);
    }

    /// `held_mask` answers only for the worker's own current leases, by
    /// key and token together.
    #[test]
    fn held_mask_is_the_workers_own_current_leases() {
        let (a, _) = counted();
        let (k1, k2) = (InfoHash([1; 20]), InfoHash([2; 20]));
        let t1 = granted(&a, A, 1);
        let t2 = granted(&a, B, 2);
        let asked = [
            (k1, t1),
            (k2, t2),
            (k1, Token(t1.0 + 9)),
            (InfoHash([3; 20]), t1),
        ];
        assert_eq!(a.held_mask(A, &asked), [true, false, false, false]);
        assert_eq!(a.held_mask(B, &asked), [false, true, false, false]);
    }

    /// The table's per-worker key index (CLUSTER-02, X-worker-839-followups)
    /// against a full scan: the same keys for each worker, and no entry for
    /// a worker holding none.
    fn assert_index_matches_a_scan(t: &LeaseTable) {
        let mut scanned: HashMap<WorkerId, HashSet<InfoHash>> = HashMap::new();
        for (k, l) in &t.leases {
            scanned.entry(l.holder).or_default().insert(*k);
        }
        assert_eq!(t.by_worker, scanned);
        for (w, keys) in &scanned {
            assert_eq!(t.held_by(*w), keys.len());
        }
    }

    proptest::proptest! {
        /// Whatever happens to the table (grants, renewals, releases,
        /// expiries, evictions, re-grants, reconciles, fetched marks), each
        /// worker's index holds exactly the keys it leases, and a worker
        /// holding none has no entry.
        #[test]
        fn the_key_index_follows_every_change(
            ops in proptest::collection::vec((0u8..9, 1u32..4, 0u8..12), 1..200)
        ) {
            let mut t = LeaseTable::new(1, 600);
            let mut now = 0;
            for (op, w, k) in ops {
                let (w, key) = (WorkerId(w), InfoHash([k; 20]));
                match op {
                    0 | 1 => {
                        let _ = t.claim(w, claim(k, 0), now);
                    }
                    2 => {
                        if let Some(l) = t.get(&key).copied() {
                            t.release(&key, l.token);
                        }
                    }
                    3 => {
                        let _ = t.evict(w);
                    }
                    4 => {
                        now += 400;
                        t.heartbeat(w, now);
                        let _ = t.expire(now);
                    }
                    5 => {
                        // A re-grant to another worker, as after an expiry.
                        if let Some(l) = t.get(&key).copied() {
                            let l = t.release(&key, l.token).unwrap();
                            t.regrant(w, key, l, now);
                        }
                    }
                    6 => {
                        // A list naming this key's lease, if it's the worker's.
                        let listed: HashSet<Token> =
                            t.get(&key).map(|l| l.token).into_iter().collect();
                        let _ = t.reconcile(w, 9, &listed);
                    }
                    7 => {
                        // Marked fetched: a later expiry takes it as stuck.
                        if let Some(l) = t.get(&key).copied() {
                            let _ = t.mark_fetched(l.holder, &key, l.token, now);
                        }
                    }
                    _ => {
                        // A renewal only.
                        now += 100;
                        t.heartbeat(w, now);
                    }
                }
                assert_index_matches_a_scan(&t);
            }
        }
    }

    /// CLUSTER-02: claims for new keys past the worker's cap are
    /// `Capped`, never leased; its own held keys still answer with their
    /// lease; the built-in worker is never capped; a worker's own cap
    /// overrides the default and can be cleared.
    #[test]
    fn claims_past_the_cap_are_capped_and_never_leased() {
        let (a, ev) = counted();
        a.set_lease_cap(Some(3));
        let claims: Vec<Claim> = (1..=5).map(|n| claim(n, 0)).collect();
        let answers = a.claim_batch(A, &claims, 1, None, None);
        let capped = answers
            .iter()
            .filter(|x| matches!(x, BatchAnswer::Capped))
            .count();
        assert_eq!((capped, a.held_by(A)), (2, 3), "{answers:?}");
        assert!(matches!(
            answers[3..],
            [BatchAnswer::Capped, BatchAnswer::Capped]
        ));
        assert_eq!(get(&ev.harvested), 3);
        assert!(a.get(&InfoHash([4; 20])).is_none());
        // Its own key again: the lease, not a cap.
        assert!(matches!(
            a.claim_batch(A, &[claim(1, 1)], 1, None, None)[0],
            BatchAnswer::Claimed {
                claimed: Claimed::Held { holder: A, .. },
                ..
            }
        ));
        // Another worker has its own room.
        assert!(matches!(
            a.claim_batch(B, &[claim(4, 0)], 1, None, None)[0],
            BatchAnswer::Claimed {
                harvested: true,
                ..
            }
        ));
        // The built-in worker is never capped.
        let local: Vec<Claim> = (20..30).map(|n| claim(n, 0)).collect();
        assert!(
            a.claim_batch(WorkerId::LOCAL, &local, 1, None, None)
                .iter()
                .all(|x| matches!(x, BatchAnswer::Claimed { .. }))
        );
        assert_eq!(a.lease_cap(WorkerId::LOCAL), None);
        // Its own cap, then back to the default.
        a.set_worker_cap(A, Some(4));
        assert_eq!(a.lease_cap(A), Some(4));
        let answers = a.claim_batch(A, &[claim(5, 0), claim(6, 0)], 1, None, None);
        assert!(
            matches!(
                answers[..],
                [BatchAnswer::Claimed { .. }, BatchAnswer::Capped]
            ),
            "{answers:?}"
        );
        a.set_worker_cap(A, None);
        assert_eq!(a.lease_cap(A), Some(3));
        // A cap lowered under what's held takes nothing back.
        assert_eq!(a.held_by(A), 4);
        assert!(matches!(
            a.claim_batch(A, &[claim(7, 0)], 1, None, None)[0],
            BatchAnswer::Capped
        ));
    }

    /// The admission is asked only about keys within the cap, and a key
    /// waiting for a re-grant counts against the cap like a new one.
    #[test]
    fn the_cap_bounds_what_admission_sees_and_takeovers() {
        let (a, _) = counted();
        a.set_lease_cap(Some(2));
        let asked = std::sync::Mutex::new(Vec::new());
        let admit = |n: usize| {
            asked.lock().unwrap().push(n);
            n
        };
        let claims: Vec<Claim> = (1..=5).map(|n| claim(n, 0)).collect();
        let answers = a.claim_batch(A, &claims, 1, Some(&admit), None);
        assert_eq!(*asked.lock().unwrap(), [2]);
        assert_eq!(
            answers
                .iter()
                .filter(|x| matches!(x, BatchAnswer::Capped))
                .count(),
            3
        );
        // B's lease expires: the key waits. A, at its cap, can't take it
        // over by claiming it.
        let _ = a.claim_batch(B, &[claim(9, 0)], 1, None, None);
        a.heartbeat(A, 700);
        assert_eq!(a.expire(700), 1);
        assert_eq!(a.pending(), 1);
        assert!(matches!(
            a.claim_batch(A, &[claim(9, 0)], 700, None, None)[0],
            BatchAnswer::Capped
        ));
        assert_eq!(a.pending(), 1);
    }

    /// With commits forgotten since the store check (a stale
    /// `checked_at`), every new key is busy, even for a worker at its cap:
    /// the claim is asked again, not counted as capped.
    #[test]
    fn a_stale_check_answers_busy_even_at_the_cap() {
        let (a, _) = counted();
        a.serve_remote();
        a.set_lease_cap(Some(1));
        let _ = a.claim_batch(A, &[claim(1, 0)], 1, None, None);
        assert_eq!(a.held_by(A), 1);
        let stale = a.commit_seq();
        for n in 0..=RECENT_COMMITS as u32 {
            let key = InfoHash({
                let mut k = [0xEE; 20];
                k[..4].copy_from_slice(&n.to_be_bytes());
                k
            });
            let c = Claim { key, ..claim(2, 0) };
            let Claimed::Granted(t) = a.claim(WorkerId::LOCAL, c, 1) else {
                panic!("a fresh key wasn't granted")
            };
            assert!(a.commit(WorkerId::LOCAL, &key, t).is_some());
        }
        assert_eq!(
            a.claim_batch(A, &[claim(3, 0)], 1, None, Some(stale))[0],
            BatchAnswer::Busy
        );
        // A fresh check: the cap.
        assert_eq!(
            a.claim_batch(A, &[claim(3, 0)], 1, None, Some(a.commit_seq()))[0],
            BatchAnswer::Capped
        );
    }

    /// Re-grants pass a target at its cap by and stop at each target's
    /// room; what's left keeps waiting.
    #[test]
    fn regrants_never_take_a_worker_past_its_cap() {
        let (a, _) = counted();
        a.set_lease_cap(Some(3));
        let c = WorkerId(3);
        let _ = a.claim_batch(A, &[claim(1, 0), claim(2, 0), claim(3, 0)], 1, None, None);
        let _ = a.claim_batch(B, &[claim(4, 0)], 1, None, None);
        let waiting: Vec<Claim> = (10..16).map(|n| claim(n, 0)).collect();
        let _ = a.claim_batch(c, &waiting, 1, None, None);
        // `c` got three (its cap), then goes silent: they wait.
        assert_eq!(a.held_by(c), 3);
        a.heartbeat(A, 700);
        a.heartbeat(B, 700);
        assert_eq!(a.expire(700), 3);
        let out = a.regrant_pending(&[A, B], 10, 700);
        assert_eq!(out.len(), 1, "{out:?}");
        assert_eq!((out[0].0, out[0].1.len()), (B, 2));
        assert_eq!((a.held_by(A), a.held_by(B), a.pending()), (3, 3, 1));
    }

    /// At the largest pool an assignment allows, the cap is within what a
    /// reconcile list can carry, so a worker under its cap can always list
    /// what it holds (WK-11b).
    #[test]
    fn the_cap_at_the_largest_pool_is_the_reconcile_lists_limit() {
        assert!(
            crate::server::ClusterServer::lease_cap_for(crate::assign::MAX_POOL_CAP)
                <= crate::proto::MAX_HOLDING
        );
        assert_eq!(
            crate::server::ClusterServer::lease_cap_for(crate::assign::DEFAULT_POOL_CAP),
            100_000
        );
    }

    /// A key built from a number, for tests that need more than 256.
    fn wide(i: u32) -> Claim {
        let mut key = [0xA5; 20];
        key[..4].copy_from_slice(&i.to_le_bytes());
        Claim {
            key: InfoHash(key),
            source: src(0),
            strategy: 1,
            at: 7_205,
        }
    }

    fn granted_all(answers: &[BatchAnswer]) -> bool {
        answers
            .iter()
            .all(|x| matches!(x, BatchAnswer::Claimed { .. }))
    }

    fn capped_all(answers: &[BatchAnswer]) -> bool {
        answers.iter().all(|x| matches!(x, BatchAnswer::Capped))
    }

    #[test]
    fn waiting_keys_count_against_their_last_holders_cap() {
        let (a, _) = counted();
        a.set_lease_cap(Some(4));
        let first: Vec<Claim> = (1..=4).map(|n| claim(n, 0)).collect();
        assert!(granted_all(&a.claim_batch(A, &first, 1, None, None)));
        assert_eq!(a.evict(A), 4);
        assert_eq!((a.held_by(A), a.pending()), (0, 4));
        // Handing them back freed no room: a new key is capped.
        assert!(capped_all(&a.claim_batch(A, &[claim(9, 0)], 2, None, None)));
        // Once another worker takes two, there's room for two.
        let out = a.regrant_pending(&[B], 2, 3);
        assert_eq!(out[0].1.len(), 2);
        let answers = a.claim_batch(A, &[claim(9, 0), claim(10, 0), claim(11, 0)], 3, None, None);
        assert!(
            matches!(
                answers[..],
                [
                    BatchAnswer::Claimed { .. },
                    BatchAnswer::Claimed { .. },
                    BatchAnswer::Capped
                ]
            ),
            "{answers:?}"
        );
        // A waiting key its last holder claims is a re-grant, not a harvest.
        assert!(matches!(
            a.claim_batch(B, &[claim(3, 0)], 4, None, None)[0],
            BatchAnswer::Claimed {
                harvested: false,
                ..
            }
        ));
    }

    #[test]
    fn a_full_worker_can_take_its_own_waiting_keys_back() {
        let (a, _) = counted();
        a.set_lease_cap(Some(4));
        let first: Vec<Claim> = (1..=4).map(|n| claim(n, 0)).collect();
        assert!(granted_all(&a.claim_batch(A, &first, 1, None, None)));
        a.heartbeat(A, 1);
        assert_eq!(a.reconcile(A, 2, &HashSet::new()), 4);
        let out = a.regrant_pending(&[A], 10, 2);
        assert_eq!(out.len(), 1);
        assert_eq!((out[0].0, out[0].1.len()), (A, 4));
        assert_eq!((a.held_by(A), a.pending()), (4, 0));
    }

    #[test]
    fn keys_handed_back_past_the_allowance_are_dropped_and_the_worker_rests() {
        let (a, ev) = counted();
        // A cap under the minimum allowance: the allowance is the cap.
        a.set_lease_cap(Some(4));
        let take = |n0: u8, at: i64| {
            let c: Vec<Claim> = (n0..n0 + 4).map(|n| claim(n, 0)).collect();
            assert!(granted_all(&a.claim_batch(A, &c, at, None, None)));
        };
        take(1, 10);
        assert_eq!(a.evict(A), 4);
        assert_eq!((a.pending(), get(&ev.evicted)), (4, 0), "within it");
        // Another worker takes them, so A has room again.
        assert_eq!(a.regrant_pending(&[B], 4, 11)[0].1.len(), 4);
        take(11, 12);
        assert_eq!(a.evict(A), 4);
        // Past it: dropped, reported lost once each, never waiting.
        assert_eq!((a.pending(), get(&ev.evicted)), (0, 4));
        for n in 11..15 {
            assert!(!a.in_flight(&InfoHash([n; 20])));
        }
        // And A rests: no claim and no re-grant for a lease TTL.
        assert!(a.resting(A, 12));
        assert!(capped_all(&a.claim_batch(
            A,
            &[claim(30, 0)],
            600,
            None,
            None
        )));
        a.claim(WorkerId::LOCAL, claim(31, 0), 13);
        a.evict(WorkerId::LOCAL);
        assert!(a.regrant_pending(&[A], 4, 600).is_empty());
        assert_eq!(a.pending(), 1);
        // After the rest, in the same window: it may claim again, but what
        // it hands back is still past its allowance.
        assert!(!a.resting(A, 12 + 600));
        assert!(granted_all(&a.claim_batch(
            A,
            &[claim(40, 0)],
            613,
            None,
            None
        )));
        a.evict(A);
        assert_eq!(get(&ev.evicted), 5);
        // In a new window it starts again.
        let later = 12 + RETURN_WINDOW_SECS + 600;
        assert!(granted_all(&a.claim_batch(
            A,
            &[claim(50, 0)],
            later,
            None,
            None
        )));
        a.evict(A);
        assert_eq!(get(&ev.evicted), 5);
        assert!(a.in_flight(&InfoHash([50; 20])));
    }

    #[test]
    fn the_allowance_is_a_share_of_the_cap_with_a_floor() {
        let (a, _) = counted();
        a.set_lease_cap(Some(100_000));
        let s = a.lock();
        assert_eq!(s.allowance(A), 100_000 / RETURN_SHARE);
        drop(s);
        a.set_lease_cap(Some(2_000));
        assert_eq!(a.lock().allowance(A), MIN_RETURN_ALLOWANCE);
        a.set_lease_cap(Some(10));
        assert_eq!(a.lock().allowance(A), 10);
        assert_eq!(a.lock().allowance(WorkerId::LOCAL), usize::MAX);
    }

    #[test]
    fn leases_marked_fetched_count_as_handed_back_too() {
        let (a, ev) = counted();
        a.set_lease_cap(Some(4));
        let mark_all = |n0: u8, at: i64| {
            let c: Vec<Claim> = (n0..n0 + 4).map(|n| claim(n, 0)).collect();
            for (c, x) in c.iter().zip(a.claim_batch(A, &c, at, None, None)) {
                let BatchAnswer::Claimed {
                    claimed: Claimed::Granted(t),
                    ..
                } = x
                else {
                    panic!("{x:?}");
                };
                assert!(matches!(
                    a.fetched(A, &c.key, t, at),
                    FetchedReport::Marked(_)
                ));
            }
        };
        mark_all(1, 1);
        a.evict(A);
        assert_eq!(a.regrant_pending(&[B], 4, 2)[0].1.len(), 4);
        // Marked again, then left a TTL past the mark: the expiry counts.
        mark_all(11, 3);
        a.heartbeat(A, 700);
        a.heartbeat(B, 700);
        assert_eq!(a.expire(700), 4);
        assert_eq!((a.pending(), get(&ev.evicted)), (0, 4));
        assert!(a.resting(A, 700));
    }

    #[test]
    fn a_key_no_target_can_take_never_holds_up_the_rest() {
        let (a, _) = counted();
        a.set_lease_cap(Some(4));
        let c = WorkerId(3);
        // C's key waits first, then A's four.
        assert!(granted_all(&a.claim_batch(
            c,
            &[claim(1, 0)],
            1,
            None,
            None
        )));
        a.evict(c);
        let mine: Vec<Claim> = (2..=5).map(|n| claim(n, 0)).collect();
        assert!(granted_all(&a.claim_batch(A, &mine, 1, None, None)));
        a.evict(A);
        // A is full (its four wait) and C is gone: A still gets its own.
        let out = a.regrant_pending(&[A], 10, 2);
        assert_eq!(out[0].1.len(), 4);
        assert_eq!(a.pending(), 1);
        // C's key now waits at the back, and goes once there's room.
        assert_eq!(
            a.regrant_pending(&[B], 10, 3)[0].1,
            vec![(InfoHash([1; 20]), a.get(&InfoHash([1; 20])).unwrap().token)]
        );
    }

    #[test]
    fn a_rest_holds_back_claims_and_regrants_until_it_ends() {
        let (a, _) = counted();
        a.set_lease_cap(Some(10));
        a.rest(A, 100);
        a.rest(A, 50); // never shortened
        assert!(capped_all(&a.claim_batch(
            A,
            &[claim(1, 0)],
            99,
            None,
            None
        )));
        a.claim(WorkerId::LOCAL, claim(2, 0), 1);
        a.evict(WorkerId::LOCAL);
        assert!(a.regrant_pending(&[A], 4, 99).is_empty());
        assert_eq!(a.regrant_pending(&[A], 4, 100)[0].1.len(), 1);
        assert!(granted_all(&a.claim_batch(
            A,
            &[claim(1, 0)],
            100,
            None,
            None
        )));
        // The built-in worker never rests.
        a.rest(WorkerId::LOCAL, 1_000);
        assert!(!a.resting(WorkerId::LOCAL, 200));
    }

    #[test]
    fn the_waiting_queue_is_bounded_and_a_backlog_holds_back_new_keys() {
        let (a, ev) = counted();
        let n = u32::try_from(PENDING_HIGH_WATER).unwrap();
        for i in 0..n {
            a.claim(WorkerId::LOCAL, wide(i), 1);
        }
        a.evict(WorkerId::LOCAL);
        assert_eq!(a.pending(), PENDING_HIGH_WATER);
        // A remote claim for a key not in flight waits; one for a waiting
        // key takes it.
        let answers = a.claim_batch(A, &[wide(n + 1), wide(0)], 2, None, None);
        assert!(
            matches!(
                answers[..],
                [
                    BatchAnswer::Busy,
                    BatchAnswer::Claimed {
                        claimed: Claimed::Granted(_),
                        harvested: false
                    }
                ]
            ),
            "{answers:?}"
        );
        // The built-in worker isn't held back.
        assert!(matches!(
            a.claim(WorkerId::LOCAL, wide(n + 2), 2),
            Claimed::Granted(_)
        ));
        // Past the queue's bound, keys handed back are dropped.
        let more = u32::try_from(MAX_PENDING).unwrap() + 10 - (n - 1);
        for i in 0..more {
            a.claim(WorkerId::LOCAL, wide(n + 10 + i), 3);
        }
        a.evict(WorkerId::LOCAL);
        assert_eq!(a.pending(), MAX_PENDING);
        assert_eq!(get(&ev.evicted), 11);
    }

    #[test]
    fn one_worker_never_takes_more_than_its_share_of_the_queue() {
        let (a, ev) = counted();
        a.set_lease_cap(Some(2_000_000));
        assert_eq!(a.lock().allowance(A), MAX_PENDING_PER_WORKER);
        let n = u32::try_from(MAX_PENDING_PER_WORKER).unwrap() + 100;
        let claims: Vec<Claim> = (0..n).map(wide).collect();
        assert!(granted_all(&a.claim_batch(A, &claims, 1, None, None)));
        a.evict(A);
        assert_eq!(a.pending(), MAX_PENDING_PER_WORKER);
        assert_eq!(get(&ev.evicted), 100);
        assert!(a.resting(A, 2));
        // Another window: still no more than its share waits.
        let later = 1 + RETURN_WINDOW_SECS + 600;
        let more: Vec<Claim> = (n..n + 10).map(wide).collect();
        a.set_lease_cap(None);
        assert!(granted_all(&a.claim_batch(A, &more, later, None, None)));
        a.evict(A);
        assert_eq!(a.pending(), MAX_PENDING_PER_WORKER);
        assert_eq!(get(&ev.evicted), 110);
    }

    #[test]
    fn a_reconcile_counts_against_the_allowance() {
        let (a, ev) = counted();
        a.set_lease_cap(Some(4));
        let take = |n0: u8, at: i64| {
            let c: Vec<Claim> = (n0..n0 + 4).map(|n| claim(n, 0)).collect();
            assert!(granted_all(&a.claim_batch(A, &c, at, None, None)));
        };
        take(1, 10);
        a.heartbeat(A, 10);
        assert_eq!(a.reconcile(A, 1, &HashSet::new()), 4);
        assert_eq!(a.regrant_pending(&[B], 4, 11)[0].1.len(), 4);
        take(11, 12);
        assert_eq!(a.reconcile(A, 1, &HashSet::new()), 4);
        assert_eq!((a.pending(), get(&ev.evicted)), (0, 4));
        assert!(a.resting(A, 12));
    }

    #[test]
    fn a_requeued_key_counts_against_its_new_holder() {
        let (a, _) = counted();
        a.set_lease_cap(Some(4));
        assert!(granted_all(&a.claim_batch(
            A,
            &[claim(1, 0)],
            1,
            None,
            None
        )));
        a.evict(A);
        assert_eq!(a.lock().parked_by(A), 1);
        let out = a.regrant_pending(&[B], 4, 2);
        let (key, token) = out[0].1[0];
        let parked = || {
            let s = a.lock();
            (s.parked_by(A), s.parked_by(B))
        };
        assert_eq!(parked(), (0, 0));
        assert!(a.requeue(&key, token));
        assert_eq!(parked(), (0, 1));
    }

    #[test]
    fn a_regrant_looks_at_a_bounded_number_of_keys() {
        let (a, _) = counted();
        a.set_lease_cap(Some(4));
        // Many keys no remote target may take, then A's own.
        for i in 0..1_000 {
            a.claim(WorkerId::LOCAL, wide(i), 1);
        }
        a.evict(WorkerId::LOCAL);
        // A is full of its own waiting keys, so only they could go to it.
        let mine: Vec<Claim> = (2..=5).map(|n| claim(n, 0)).collect();
        assert!(granted_all(&a.claim_batch(A, &mine, 1, None, None)));
        a.evict(A);
        let before = a.lock().order.len();
        assert!(a.regrant_pending(&[A], 1, 2).is_empty());
        // At most REGRANT_LOOK keys were looked at, and all wait still.
        assert_eq!(a.pending(), 1_004);
        assert_eq!(a.lock().order.len(), before);
    }

    #[test]
    fn the_waiting_order_is_compacted_as_keys_leave() {
        let (a, _) = counted();
        for i in 0..5_000 {
            a.claim(WorkerId::LOCAL, wide(i), 1);
        }
        a.evict(WorkerId::LOCAL);
        for i in 0..4_000 {
            a.claim(WorkerId::LOCAL, wide(i), 2);
        }
        let s = a.lock();
        assert_eq!(s.pending.len(), 1_000);
        assert!(
            s.order.len() <= 2 * s.pending.len() + ORDER_SLACK,
            "{}",
            s.order.len()
        );
    }

    #[test]
    fn compaction_keeps_one_place_per_waiting_key() {
        let (a, _) = counted();
        for i in 0..3_001 {
            a.claim(WorkerId::LOCAL, wide(i), 1);
        }
        a.evict(WorkerId::LOCAL);
        // Keys 0..500 are taken and parked again: a second place each.
        for i in 0..500 {
            a.claim(WorkerId::LOCAL, wide(i), 2);
        }
        a.evict(WorkerId::LOCAL);
        // Taking others out triggers the compaction while 0..500 wait.
        for i in 500..2_600 {
            a.claim(WorkerId::LOCAL, wide(i), 3);
        }
        let s = a.lock();
        assert_eq!(s.pending.len(), 901);
        let unique: HashSet<_> = s.order.iter().collect();
        assert_eq!(unique.len(), s.order.len(), "no key has two places");
        assert!(s.order.len() <= 2 * s.pending.len() + ORDER_SLACK);
    }

    /// What the saved fetch queue says of `key`: its lease's holder and
    /// token, if it was held.
    type Rows = HashMap<InfoHash, Option<(WorkerId, Token)>>;

    fn rows(out: Vec<Outstanding>) -> Rows {
        out.into_iter().map(|(k, _, held)| (k, held)).collect()
    }

    #[derive(Debug, Clone)]
    enum SaveOp {
        /// Worker 0 is the built-in one.
        Claim(u8, u8),
        /// A late result's lease.
        Late(u8, u8),
        End(u8, bool),
        Evict(u8),
        Regrant,
        BeginSave,
        /// Whether it was written, and whether it was reported so.
        EndSave(bool, bool),
        Take(usize),
        Updated(bool, bool),
        /// Which saved leases aren't given back to their holders, by key.
        Restart(u8),
    }

    fn save_op() -> impl proptest::strategy::Strategy<Value = SaveOp> {
        use proptest::prelude::*;
        prop_oneof![
            6 => (0u8..4, 0u8..6).prop_map(|(w, k)| SaveOp::Claim(w, k)),
            2 => (1u8..4, 0u8..6).prop_map(|(w, k)| SaveOp::Late(w, k)),
            3 => (0u8..6, any::<bool>()).prop_map(|(k, c)| SaveOp::End(k, c)),
            2 => (1u8..4).prop_map(SaveOp::Evict),
            3 => Just(SaveOp::Regrant),
            2 => Just(SaveOp::BeginSave),
            2 => any::<(bool, bool)>().prop_map(|(w, told)| SaveOp::EndSave(w, w && told)),
            3 => (1usize..4).prop_map(SaveOp::Take),
            3 => (prop::bool::weighted(0.8), prop::bool::weighted(0.8))
                .prop_map(|(w, told)| SaveOp::Updated(w, w && told)),
            1 => any::<u8>().prop_map(SaveOp::Restart),
        ]
    }

    proptest::proptest! {
        /// §19.8: whenever the coordinator stops, a crash included, the
        /// saved rows name no lease older than the last one a remote
        /// worker was given for that key. Saves and row updates may fail,
        /// and may be under way at any point.
        #[test]
        fn a_saved_row_never_names_a_lease_older_than_the_last_granted(
            ops in proptest::collection::vec(save_op(), 1..120)
        ) {
            let fresh = |epoch| LeaseAuthority::new(epoch, 600, Arc::new(NoEvents));
            let mut epoch = 1;
            let mut a = fresh(epoch);
            a.follow_saves(&[]);
            let mut disk = Rows::new();
            let mut saving: Option<Rows> = None;
            let mut updating: Vec<(InfoHash, Token)> = Vec::new();
            let mut last: HashMap<InfoHash, Token> = HashMap::new();
            for op in ops {
                match op {
                    SaveOp::Claim(0, k) => {
                        // Its hints go to a remote holder with its token.
                        let c = claim(k + 1, 0);
                        if let Claimed::Held { token, .. } = a.claim(WorkerId::LOCAL, c, 0)
                            && a.hint_holder(&c.key, token).is_some_and(|w| w != WorkerId::LOCAL)
                        {
                            last.insert(c.key, token);
                        }
                    }
                    SaveOp::Late(w, k) => {
                        // Nobody is told of it here: `last` stays.
                        let c = claim(k + 1, 0);
                        let lease = RestoredLease {
                            cohort: 0,
                            source: c.source,
                            sources: 1,
                            strategy: 0,
                            discovered_at: 0,
                        };
                        a.restore_if_free(WorkerId(u32::from(w)), c.key, lease, 0, a.commit_seq());
                    }
                    SaveOp::Claim(w, k) => {
                        let c = claim(k + 1, 0);
                        // A held key's holder is told its lease: in the
                        // answer to its own claim, or with another's hints.
                        match a.claim_batch(WorkerId(u32::from(w)), &[c], 0, None, None)[0] {
                            BatchAnswer::Claimed { claimed: Claimed::Granted(t), .. } => {
                                last.insert(c.key, t);
                            }
                            BatchAnswer::Claimed { claimed: Claimed::Held { holder, token }, .. }
                                if holder != WorkerId::LOCAL =>
                            {
                                last.insert(c.key, token);
                            }
                            _ => {}
                        }
                    }
                    SaveOp::End(k, commit) => {
                        let key = InfoHash([k + 1; 20]);
                        if let Some(l) = a.get(&key) {
                            if commit {
                                a.commit(l.holder, &key, l.token);
                            } else {
                                a.report(l.holder, &key, l.token, Some(1));
                            }
                        }
                    }
                    SaveOp::Evict(w) => {
                        a.evict(WorkerId(u32::from(w)));
                    }
                    SaveOp::Regrant => {
                        let targets = [WorkerId(1), WorkerId(2), WorkerId(3)];
                        for (_, keys) in a.regrant_pending(&targets, 4, 0) {
                            last.extend(keys);
                        }
                    }
                    SaveOp::BeginSave if saving.is_none() => {
                        saving = Some(rows(a.begin_save()));
                    }
                    SaveOp::EndSave(written, told) => {
                        // The writer takes its writes in order.
                        if updating.is_empty() && let Some(new) = saving.take() {
                            if written {
                                disk = new;
                            }
                            a.end_save(told);
                        }
                    }
                    SaveOp::Take(n) if updating.is_empty() => updating = a.take_ended(n),
                    SaveOp::Updated(written, told) => {
                        let batch = std::mem::take(&mut updating);
                        if written {
                            for (k, _) in &batch {
                                if let Some(held) = disk.get_mut(k) {
                                    *held = None;
                                }
                            }
                        }
                        a.ended_saved(&batch, told);
                    }
                    SaveOp::Restart(not) => {
                        epoch += 1;
                        a = fresh(epoch);
                        (saving, updating) = (None, Vec::new());
                        let mut not_restored = Vec::new();
                        for (k, held) in &disk {
                            if let Some((w, t)) = held {
                                if not & (1 << k.0[0]) != 0 {
                                    not_restored.push((*k, *t));
                                    continue;
                                }
                                let c = claim(k.0[0], 0);
                                let lease = RestoredLease {
                                    cohort: 0,
                                    source: c.source,
                                    sources: 1,
                                    strategy: 0,
                                    discovered_at: 0,
                                };
                                proptest::prop_assert!(a.restore_held(*w, *k, *t, lease, 0));
                            }
                        }
                        a.follow_saves(&not_restored);
                        epoch = a.epoch();
                    }
                    SaveOp::BeginSave | SaveOp::Take(_) => {}
                }
                for (k, held) in &disk {
                    if let (Some((_, t)), Some(newest)) = (held, last.get(k)) {
                        proptest::prop_assert!(t >= newest, "{k:?}: {t:?} saved, {newest:?} given");
                    }
                }
            }
            // Nothing waits for good: with the writes done, every waiting
            // key can be granted.
            a.end_save(saving.is_some());
            a.ended_saved(&updating, false);
            loop {
                let batch = a.take_ended(2);
                if batch.is_empty() {
                    break;
                }
                a.ended_saved(&batch, true);
            }
            while !a.regrant_pending(&[WorkerId(9)], 4, 0).is_empty() {}
            proptest::prop_assert_eq!(a.pending(), 0);
        }
    }

    /// The lease of a late result is told to no remote worker, its holder
    /// included, until the key's saved row is updated, and is then answered
    /// as any other.
    #[test]
    fn a_late_results_lease_is_told_once_its_saved_row_is_updated() {
        const C: WorkerId = WorkerId(3);
        let a = LeaseAuthority::new(1, 600, Arc::new(NoEvents));
        a.follow_saves(&[]);
        let c = claim(1, 0);
        let ask = |w| a.claim_batch(w, &[c], 0, None, None)[0];
        let BatchAnswer::Claimed {
            claimed: Claimed::Granted(first),
            ..
        } = ask(A)
        else {
            panic!("a new key is granted");
        };
        a.begin_save();
        a.end_save(true);
        a.report(A, &c.key, first, Some(1)).unwrap();
        let lease = RestoredLease {
            cohort: 0,
            source: c.source,
            sources: 1,
            strategy: 0,
            discovered_at: 0,
        };
        a.restore_if_free(B, c.key, lease, 0, a.commit_seq());
        let late = a.get(&c.key).unwrap();
        assert_eq!(late.holder, B);
        let waits = || {
            assert_eq!((ask(B), ask(C)), (BatchAnswer::Busy, BatchAnswer::Busy));
            assert_eq!(a.hint_holder(&c.key, late.token), None);
        };

        waits();
        // Asked for, so its row is updated. A failed update changes nothing.
        assert_eq!(a.take_ended(9), [(c.key, first)]);
        waits();
        a.ended_saved(&[(c.key, first)], false);
        waits();
        // Nor does a save that's running, or fails.
        a.begin_save();
        waits();
        assert!(a.take_ended(9).is_empty());
        a.end_save(false);
        waits();
        assert_eq!(a.take_ended(9), [(c.key, first)]);
        a.ended_saved(&[(c.key, first)], true);

        let held = Claimed::Held {
            holder: B,
            token: late.token,
        };
        for w in [B, C] {
            assert!(matches!(ask(w), BatchAnswer::Claimed { claimed, .. } if claimed == held));
        }
        assert_eq!(a.hint_holder(&c.key, late.token), Some(B));
    }

    /// What's remembered of ended leases is bounded by the last save: a
    /// lease granted since isn't remembered, and past
    /// [`SAVED_IDLE`] the rows are updated without waiting for a claim.
    #[test]
    fn ended_leases_are_remembered_only_for_saved_rows() {
        let a = LeaseAuthority::new(1, 600, Arc::new(NoEvents));
        a.follow_saves(&[]);
        let key = |i: u32| {
            let mut k = [0; 20];
            k[..4].copy_from_slice(&i.to_be_bytes());
            InfoHash(k)
        };
        let n = u32::try_from(SAVED_IDLE).unwrap() + 100;
        let claims = |from: u32, to: u32| -> Vec<Claim> {
            (from..to)
                .map(|i| Claim {
                    key: key(i),
                    ..claim(1, 0)
                })
                .collect()
        };
        let lose = |from: u32, to: u32| {
            for i in from..to {
                let l = a.get(&key(i)).unwrap();
                a.report(A, &key(i), l.token, Some(1)).unwrap();
            }
        };
        a.claim_batch(A, &claims(0, n), 0, None, None);
        a.begin_save();
        a.end_save(true);
        a.claim_batch(A, &claims(n, n + 50), 0, None, None);
        lose(n, n + 50);
        assert_eq!(a.ended_unsaved(), 0, "never saved");
        lose(0, n - 100);
        assert_eq!(a.ended_unsaved(), SAVED_IDLE);
        assert!(a.take_ended(usize::MAX).is_empty(), "nobody wants them");
        lose(n - 100, n);
        assert_eq!(a.take_ended(usize::MAX).len(), 100, "past the bound");
        a.begin_save();
        a.end_save(true);
        assert_eq!(a.ended_unsaved(), 0, "the save replaced the rows");
    }

    /// An update's answer counts only for the lease it was taken for: one
    /// that ended since keeps its key waiting.
    #[test]
    fn a_late_update_clears_no_newer_lease() {
        let a = LeaseAuthority::new(1, 600, Arc::new(NoEvents));
        a.follow_saves(&[]);
        let key = claim(1, 0).key;
        let save = || {
            a.begin_save();
            a.end_save(true);
        };
        let lease_and_lose = || {
            let Claimed::Granted(t) = a.claim(A, claim(1, 0), 0) else {
                panic!("granted")
            };
            save();
            a.report(A, &key, t, Some(1)).unwrap();
            t
        };
        let first = lease_and_lose();
        let ask = || a.claim_batch(B, &[claim(1, 0)], 0, None, None)[0];
        assert_eq!(ask(), BatchAnswer::Busy);
        let taken = a.take_ended(10);
        assert_eq!(taken, [(key, first)]);
        // The update is still under way as a save replaces the row, and the
        // key is leased, saved and lost again.
        save();
        let second = lease_and_lose();
        assert_ne!(first, second);
        a.ended_saved(&taken, true);
        assert_eq!(ask(), BatchAnswer::Busy, "the second is still saved");
        a.ended_saved(&taken, false);
        assert_eq!(a.take_ended(10), [(key, second)]);
        assert!(a.take_ended(10).is_empty(), "once");
        a.ended_saved(&[(key, second)], true);
        assert!(matches!(ask(), BatchAnswer::Claimed { .. }));
    }

    /// What's remembered of ended leases stops growing at [`SAVED_FULL`]: no
    /// remote worker gets a new key until a save or updates bring it down.
    #[test]
    fn failing_saves_stop_new_grants_before_memory_grows() {
        let a = LeaseAuthority::new(1, 600, Arc::new(NoEvents));
        a.follow_saves(&[]);
        let mut n = 0u32;
        let mut batch = |len: u32| -> Vec<Claim> {
            let keys = n..n + len;
            n += len;
            keys.map(|i| {
                let mut k = [0; 20];
                k[..4].copy_from_slice(&i.to_be_bytes());
                Claim {
                    key: InfoHash(k),
                    ..claim(1, 0)
                }
            })
            .collect()
        };
        let granted = |claims: &[Claim]| {
            let answers = a.claim_batch(A, claims, 0, None, None);
            answers
                .iter()
                .filter(|a| matches!(a, BatchAnswer::Claimed { .. }))
                .count()
        };
        let each = u32::try_from(SAVED_IDLE).unwrap();
        let mut rounds = 0;
        loop {
            let claims = batch(each);
            if granted(&claims) == 0 {
                break;
            }
            a.begin_save();
            a.end_save(false);
            for c in &claims {
                let l = a.get(&c.key).unwrap();
                a.report(A, &c.key, l.token, Some(1)).unwrap();
            }
            rounds += 1;
            assert!(rounds < 10, "still granting");
        }
        assert!(a.ended_unsaved() <= SAVED_FULL + SAVED_IDLE);
        assert!(matches!(
            a.claim(WorkerId::LOCAL, claim(9, 0), 0),
            Claimed::Granted(_)
        ));
        a.begin_save();
        assert_eq!(granted(&batch(1)), 0, "nor while a save runs");
        a.end_save(true);
        assert_eq!(granted(&batch(10)), 10);
        assert_eq!(a.ended_unsaved(), 0);
    }
}
