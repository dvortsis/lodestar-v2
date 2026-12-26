//! What the coordinator really did with each lease, as recorded around
//! every step, and the checks over it. Each check is a plain function over
//! the records, so its tests can hand it a bad one.

use std::collections::{HashMap, HashSet};

use lodestar_cluster::WorkerId;
use lodestar_cluster::proto::MINOR_ENDED;
use lodestar_metainfo::InfoHash;

use super::chaos::check::{FetchRecord, Funnel};
use super::plan::Skew;

pub type Hash = [u8; 20];
/// Each leased key's holder and token.
pub type Table = HashMap<Hash, (WorkerId, u64)>;

/// Why a lease ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Why {
    /// A tick's expiry.
    Expired,
    /// Its holder reconnected without listing it.
    Returned,
    /// Its holder reported a loss.
    Lost,
    /// Its key's row was committed.
    Stored,
    /// The coordinator restarted and doesn't have it any more.
    Restart,
}

/// What a step may end leases by.
pub enum Cause<'a> {
    /// One tick, at `now_ms`. `heard` is when each worker last reached the
    /// coordinator, `accepted` when each lease's results were accepted.
    Tick {
        now_ms: i64,
        ttl_ms: i64,
        heard: &'a HashMap<WorkerId, i64>,
        accepted: &'a HashMap<(Hash, u64), i64>,
    },
    /// `worker` connected and listed these leases.
    Connect {
        worker: WorkerId,
        listed: &'a HashSet<(Hash, u64)>,
    },
    /// Losses reported under these leases.
    Losses(&'a HashSet<(Hash, u64)>),
    /// The coordinator started again. Every remote lease comes back as it
    /// was, but for the keys in `forgotten`; a lease that had ended comes
    /// back only for the keys in `revived`. The built-in worker's leases
    /// get new tokens at every start.
    Restart {
        forgotten: &'a HashSet<Hash>,
        revived: &'a HashSet<Hash>,
    },
    /// Nothing the harness did.
    Nothing,
}

#[derive(Debug, Default)]
pub struct Ledger {
    /// Each ended lease, with the length of the fetch log then.
    ends: HashMap<u64, (Why, usize)>,
    /// Who each token was issued to, for good.
    issued: HashMap<u64, (Hash, WorkerId)>,
    table: Table,
}

impl Ledger {
    pub fn table(&self) -> &Table {
        &self.table
    }

    pub fn why(&self, token: u64) -> Option<Why> {
        self.ends.get(&token).map(|e| e.0)
    }

    /// Fencing: a coordinator that starts issues in a later epoch than any
    /// token so far.
    pub fn starts_in(&self, epoch: u32) -> Result<(), String> {
        match self.issued.keys().map(|t| (t >> 32) as u32).max() {
            Some(last) if epoch <= last => Err(format!(
                "fencing: epoch {epoch} after a token of epoch {last}"
            )),
            _ => Ok(()),
        }
    }

    /// The keys whose lease in `rows`, the saved queue's, may come back at
    /// a start, though it ended: no remote worker was given the key after
    /// it.
    pub fn may_come_back(&self, rows: &HashMap<Hash, u64>) -> HashSet<Hash> {
        let mut last: HashMap<&Hash, u64> = HashMap::new();
        for (&token, (key, holder)) in &self.issued {
            if *holder != WorkerId::LOCAL {
                let l = last.entry(key).or_default();
                *l = token.max(*l);
            }
        }
        (rows.iter())
            .filter(|&(k, t)| last.get(k) == Some(t))
            .map(|(&k, _)| k)
            .collect()
    }

    /// Whether a worker of `minor` may still hold this ended lease: it's too
    /// old to be told which ended, and the lease's end is recorded.
    pub fn untold(&self, minor: u16, token: u64) -> bool {
        minor < MINOR_ENDED && self.why(token).is_some_and(|y| y != Why::Stored)
    }

    /// Whether `holder` fetches `key` under a lease it still has; `false`
    /// if the key was stored meanwhile by an earlier accepted batch
    /// (X-cluster-funnel-commit). Any other lease that ended under a
    /// worker that holds it is the coordinator's mistake.
    pub fn may_fetch(&self, key: &Hash, holder: WorkerId, token: u64) -> Result<bool, String> {
        if self.table.get(key) == Some(&(holder, token)) {
            return Ok(true);
        }
        match self.why(token) {
            Some(Why::Stored) => Ok(false),
            why => Err(format!(
                "exactly-once: {holder:?} still holds lease {token:#x}, which ended: {why:?}"
            )),
        }
    }

    /// Fencing: a token names one lease, whatever restarts came between.
    pub fn issue(&mut self, key: Hash, holder: WorkerId, token: u64) -> Result<(), String> {
        let first = *self.issued.entry(token).or_insert((key, holder));
        if first != (key, holder) {
            return Err(format!(
                "fencing: token {token:#x} issued twice: to {first:?}, then {:?}",
                (key, holder)
            ));
        }
        Ok(())
    }

    /// A lease a worker was handed. One granted and ended between two looks
    /// was never in the table: its end is recorded here, if its key was
    /// stored (an earlier accepted batch's commit ends a re-grant,
    /// X-cluster-funnel-commit). Nothing else explains it, so any other
    /// stays without an end and can't be fetched under.
    pub fn handed(
        &mut self,
        lease: (Hash, WorkerId, u64),
        stored: bool,
        fetches: usize,
    ) -> Result<(), String> {
        let (key, holder, token) = lease;
        self.issue(key, holder, token)?;
        let live = self.table.get(&key).is_some_and(|l| l.1 == token);
        if stored && !live {
            self.ends.entry(token).or_insert((Why::Stored, fetches));
        }
        Ok(())
    }

    /// Takes in the leases as they are after a step: each one gone or
    /// replaced must have ended by something `cause` allows, or by its
    /// key's commit. Returns why each ended.
    pub fn observe(
        &mut self,
        now: Table,
        stored: impl Fn(&Hash) -> bool,
        cause: &Cause,
        fetches: usize,
    ) -> Result<Vec<Why>, String> {
        let before = std::mem::take(&mut self.table);
        if let Cause::Restart { revived, .. } = cause {
            for (key, lease) in &now {
                let new = before.get(key) != Some(lease);
                if new && lease.0 != WorkerId::LOCAL && !revived.contains(key) {
                    return Err(format!(
                        "exactly-once: {lease:?} of {key:02x?} appeared with the restart"
                    ));
                }
            }
        }
        let mut ended = Vec::new();
        for (key, (holder, token)) in before {
            if now.get(&key).is_some_and(|&(_, t)| t == token) {
                continue;
            }
            let lease = (key, token);
            let why = match cause {
                _ if stored(&key) => Why::Stored,
                Cause::Restart { forgotten, .. } => {
                    if holder != WorkerId::LOCAL && !forgotten.contains(&key) {
                        return Err(format!(
                            "exactly-once: lease {token:#x} of {key:02x?} held by {holder:?} \
                             didn't come back after the restart"
                        ));
                    }
                    Why::Restart
                }
                Cause::Tick {
                    now_ms,
                    ttl_ms,
                    heard,
                    accepted,
                } => {
                    let old = |at: Option<&i64>| at.is_some_and(|at| now_ms - at > *ttl_ms);
                    // The built-in worker is never in `heard`, and its leases
                    // never expire.
                    if !old(heard.get(&holder)) && !old(accepted.get(&lease)) {
                        return Err(format!(
                            "exactly-once: lease {token:#x} of {key:02x?} expired, but {holder:?} \
                             wasn't silent for a TTL"
                        ));
                    }
                    Why::Expired
                }
                Cause::Connect { worker, listed } if holder == *worker => {
                    if listed.contains(&lease) {
                        return Err(format!(
                            "exactly-once: lease {token:#x} taken from {holder:?}, which listed it"
                        ));
                    }
                    Why::Returned
                }
                Cause::Losses(lost) if lost.contains(&lease) => Why::Lost,
                _ => {
                    return Err(format!(
                        "exactly-once: lease {token:#x} of {key:02x?} held by {holder:?} ended \
                         with nothing to end it"
                    ));
                }
            };
            self.ends.insert(token, (why, fetches));
            ended.push(why);
        }
        for (&key, &(holder, token)) in &now {
            self.issue(key, holder, token)?;
            // A lease back from the saved queue is live: it ends anew.
            self.ends.remove(&token);
        }
        self.table = now;
        Ok(ended)
    }

    /// §19.8 exactly-once: a key is fetched again only under another
    /// lease, and only once the earlier fetch's own lease is recorded as
    /// ended, by anything but the key's own commit. Neither time passing nor
    /// a restart excuses it by itself.
    pub fn double_fetches(&self, log: &[FetchRecord]) -> Vec<String> {
        let mut by_key: HashMap<InfoHash, Vec<(usize, &FetchRecord)>> = HashMap::new();
        for (i, f) in log.iter().enumerate() {
            by_key.entry(f.key).or_default().push((i, f));
        }
        let mut out = Vec::new();
        for (key, fetches) in by_key {
            for (n, &(i, b)) in fetches.iter().enumerate() {
                for &(_, a) in &fetches[..n] {
                    let end = self.ends.get(&a.token);
                    let excused = |&(why, at): &(Why, usize)| why != Why::Stored && at <= i;
                    if a.token == b.token || !end.is_some_and(excused) {
                        out.push(format!("{key:?}: {a:?}, then {b:?} (its end: {end:?})"));
                    }
                }
            }
        }
        out.sort();
        out
    }
}

/// The coordinator's own count of a tick's expiries against those the
/// ledger saw: equal, but for leases whose key was stored during the tick
/// (ended by either).
pub fn expiries_agree(ended: &[Why], counted: u64) -> Result<(), String> {
    let n = |w| ended.iter().filter(|&&e| e == w).count() as u64;
    let (expired, stored) = (n(Why::Expired), n(Why::Stored));
    if counted < expired || counted > expired + stored {
        return Err(format!(
            "exactly-once: {expired} leases seen to expire ({stored} stored), {counted} counted"
        ));
    }
    Ok(())
}

/// What a coordinator crash left behind.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CrashView {
    /// Keys in flight at the crash, neither stored nor in the saved queue.
    pub unsaved: HashSet<Hash>,
    /// Keys in the saved queue, but ended by a loss before the crash.
    pub ended_since: HashSet<Hash>,
    /// Keys in the saved queue whose row names no holder: at the next start
    /// they're the built-in worker's.
    pub unnamed: HashSet<Hash>,
    /// The lease each of the other rows names.
    pub named: HashMap<Hash, u64>,
    pub uncounted: Uncounted,
    /// Of the uncounted rows, those whose find isn't counted either: the
    /// recount adds both.
    pub unfound: i64,
}

/// What a run did whose count isn't on disk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Uncounted {
    pub rows: i64,
    pub losses: i64,
    pub finds: i64,
}

/// What a crash may leave, from what its step did after the queue's save.
#[derive(Debug, Clone, Default)]
pub struct Since {
    pub found: HashSet<Hash>,
    pub lost: HashSet<Hash>,
    /// The leases remote workers have held all along since the save: their
    /// rows still name them.
    pub kept: HashSet<Hash>,
    /// At most these counts were still in memory.
    pub made: Uncounted,
}

impl CrashView {
    /// Whether what the crash's own step did since the save explains all of
    /// it: an older lease missing, or an older count, is a failure. And the
    /// leases and the counts are of one moment: a find that's uncounted but
    /// has a row, or the reverse, must have an uncounted end like it.
    pub fn explained_by(&self, since: &Since) -> Result<(), String> {
        let (u, m) = (&self.uncounted, &since.made);
        let counts = [(u.rows, m.rows), (u.losses, m.losses), (u.finds, m.finds)];
        if !self.unsaved.is_subset(&since.found)
            || !self.ended_since.is_subset(&since.lost)
            || !self.unnamed.is_disjoint(&since.kept)
            || !counts.iter().all(|(lost, made)| (0..=*made).contains(lost))
            || u.finds - self.unsaved.len() as i64
                != u.losses - self.ended_since.len() as i64 + self.unfound
        {
            return Err(format!(
                "the crash lost more than its step explains: {self:x?}, of {since:x?}"
            ));
        }
        Ok(())
    }
}

/// The remote leases in `saved` (as they were at the queue's save) that are
/// the same in `now`. Any other key has changed hands since, or its lease
/// has ended.
pub fn kept(saved: &Table, now: &Table) -> HashSet<Hash> {
    (saved.iter())
        .filter(|&(k, l)| l.0 != WorkerId::LOCAL && now.get(k) == Some(l))
        .map(|(&k, _)| k)
        .collect()
}

/// Leases whose holder doesn't have them: `held` is what each worker holds.
/// Only one whose results were accepted before a crash (`lost`) may be
/// left so; those are counted, and any other is returned as the error.
pub fn stranded(
    table: &Table,
    held: &HashSet<(WorkerId, Hash, u64)>,
    lost: &HashSet<(Hash, u64)>,
) -> Result<usize, Vec<(Hash, u64)>> {
    let missing: Vec<(Hash, u64)> = (table.iter())
        .filter(|&(k, &(w, t))| w != WorkerId::LOCAL && !held.contains(&(w, *k, t)))
        .map(|(&k, &(_, t))| (k, t))
        .collect();
    let (left, never): (Vec<_>, Vec<_>) = missing.into_iter().partition(|l| lost.contains(l));
    if never.is_empty() {
        Ok(left.len())
    } else {
        Err(never)
    }
}

/// What the coordinator shows of itself around a refused `Hello`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub leases: Table,
    pub waiting: usize,
    pub counts: Funnel,
    pub sessions: u64,
    pub version_refused: u64,
    /// Every worker as the coordinator describes it: its session, when it
    /// was last heard, and the rest.
    pub workers: String,
}

/// Version skew: `n` refusals changed nothing but their own count.
pub fn refused_cleanly(before: &Shown, after: &Shown, n: u64) -> Result<(), String> {
    let expected = Shown {
        version_refused: before.version_refused + n,
        ..before.clone()
    };
    if *after != expected {
        return Err(format!(
            "version skew: {n} refusals left {after:x?}, not {expected:x?}"
        ));
    }
    Ok(())
}

/// A worker below minor 4 is told only how many of the leases it listed
/// have ended. That must be true: as many as it no longer held before its
/// list went out, or up to as many as after it (a commit may end one in
/// between). None may be `named` to it.
pub fn told_right(
    worker: WorkerId,
    listed: &HashSet<(Hash, u64)>,
    before: &Table,
    after: &Table,
    told: u64,
    named: u64,
) -> Result<(), String> {
    if named > 0 {
        return Err(format!(
            "version skew: {named} ended leases named to {worker:?}, too old for `Ended`"
        ));
    }
    let gone = |t: &Table| {
        (listed.iter())
            .filter(|(k, token)| t.get(k) != Some(&(worker, *token)))
            .count() as u64
    };
    let (least, most) = (gone(before), gone(after));
    if !(least..=most).contains(&told) {
        return Err(format!(
            "version skew: {worker:?} was told {told} of its leases ended; {least} to {most} had"
        ));
    }
    Ok(())
}

/// What became of a lease its worker held when a `Hello` of another major
/// was refused. Silent for a TTL, it must have lost it. Otherwise it still
/// has it, unless the key was stored, or the lease was one a crash left it
/// with (`lost`), which a reconnect gives back.
pub fn after_refusal(skew: Skew, kept: bool, why: Option<Why>, lost: bool) -> Result<(), String> {
    let right = match (skew, why) {
        (Skew::Silent, _) => !kept && matches!(why, Some(Why::Expired | Why::Stored)),
        (Skew::Away, Some(Why::Returned)) => lost,
        _ => kept || why == Some(Why::Stored),
    };
    if !right {
        return Err(format!(
            "version skew: after {skew:?}, a lease is kept: {kept}, ended: {why:?}"
        ));
    }
    Ok(())
}

/// How each key found must have ended: stored if it fetches, and only then.
pub fn ended_right(keys: &[(Hash, bool)], stored: &HashSet<Hash>) -> Result<(), String> {
    match keys
        .iter()
        .find(|(k, fetches)| stored.contains(k) != *fetches)
    {
        Some((k, fetches)) => Err(format!("{k:02x?} (fetches: {fetches}) ended wrong")),
        None => Ok(()),
    }
}

/// §19.8's identity, on its own.
pub fn adds_up(f: &Funnel) -> Result<(), String> {
    if f.harvested != f.stored + f.lost - f.late + f.in_flight {
        return Err(format!("the counts on disk don't add up: {f:?}"));
    }
    Ok(())
}

/// What the store must count, from what the run did.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Made {
    pub finds: i64,
    pub rows: i64,
    pub losses: i64,
}

/// Each find, row and loss counted exactly once, and §19.8's identity.
pub fn counted_once(f: &Funnel, m: &Made) -> bool {
    (f.harvested, f.stored, f.lost) == (m.finds, m.rows, m.losses) && adds_up(f).is_ok()
}

/// Fencing: every report and record sent under a token that isn't current
/// was counted stale, nothing else was, and none was committed.
pub fn all_stale(sent: (u64, u64), counted: (u64, u64), committed: u64) -> Result<(), String> {
    if sent != counted || committed > 0 {
        return Err(format!(
            "fencing: {sent:?} stale reports and records sent, {counted:?} counted stale, \
             {committed} committed"
        ));
    }
    Ok(())
}

/// A replay of a segment whose keys are all stored and out of flight:
/// every record stale, none committed.
pub fn replayed_once(records: u64, committed: u64, stale: u64) -> Result<(), String> {
    if (committed, stale) != (0, records) {
        return Err(format!(
            "spool replay: {records} records replayed: {committed} committed, {stale} stale"
        ));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const TTL: i64 = 600_000;
    const K: Hash = [1; 20];
    const A: WorkerId = WorkerId(1);
    const B: WorkerId = WorkerId(2);

    fn leased(holder: WorkerId, token: u64) -> Table {
        Table::from([(K, (holder, token))])
    }

    /// `A` holds the key under token 1; then `now`, by `cause`.
    fn after(now: Table, stored: bool, cause: &Cause) -> Result<(Ledger, Vec<Why>), String> {
        let mut l = Ledger::default();
        l.observe(leased(A, 1), |_| false, &Cause::Nothing, 0)?;
        let why = l.observe(now, |_| stored, cause, 1)?;
        Ok((l, why))
    }

    fn fetch(node: usize, token: u64) -> FetchRecord {
        FetchRecord {
            key: InfoHash(K),
            node,
            token,
            generation: 0,
            at_ms: 0,
            lost: false,
        }
    }

    fn tick(heard_ago: i64, accepted_ago: Option<i64>) -> Result<Vec<Why>, String> {
        let heard = HashMap::from([(A, 10 * TTL - heard_ago)]);
        let accepted = accepted_ago
            .map(|ago| ((K, 1), 10 * TTL - ago))
            .into_iter()
            .collect();
        let cause = Cause::Tick {
            now_ms: 10 * TTL,
            ttl_ms: TTL,
            heard: &heard,
            accepted: &accepted,
        };
        after(leased(B, 2), false, &cause).map(|(_, why)| why)
    }

    #[test]
    fn an_expiry_needs_a_silent_holder_or_an_old_acceptance() {
        assert_eq!(tick(TTL + 1, None), Ok(vec![Why::Expired]));
        assert_eq!(tick(0, Some(TTL + 1)), Ok(vec![Why::Expired]));
        assert!(tick(0, None).is_err(), "a live holder's lease");
        assert!(tick(TTL, Some(TTL)).is_err(), "within the TTL");
        // A holder never heard: the built-in worker, whose leases never
        // expire.
        let (heard, accepted) = (HashMap::new(), HashMap::new());
        let cause = Cause::Tick {
            now_ms: 10 * TTL,
            ttl_ms: TTL,
            heard: &heard,
            accepted: &accepted,
        };
        let mut l = Ledger::default();
        let local = leased(WorkerId::LOCAL, 1);
        l.observe(local, |_| false, &Cause::Nothing, 0)
            .expect("a grant");
        assert!(l.observe(leased(B, 2), |_| false, &cause, 0).is_err());
    }

    #[test]
    fn a_lease_ends_only_by_what_the_step_did() {
        let lease = HashSet::from([(K, 1)]);
        let none = HashSet::new();
        assert!(after(leased(B, 2), false, &Cause::Nothing).is_err());
        assert!(after(leased(B, 2), false, &Cause::Losses(&none)).is_err());
        assert!(after(Table::new(), false, &Cause::Losses(&lease)).is_ok());
        assert!(after(Table::new(), true, &Cause::Nothing).is_ok(), "stored");
        let connect = |worker, listed| Cause::Connect { worker, listed };
        assert!(after(leased(B, 2), false, &connect(A, &none)).is_ok());
        assert!(after(leased(B, 2), false, &connect(A, &lease)).is_err());
        assert!(after(leased(B, 2), false, &connect(B, &none)).is_err());
    }

    #[test]
    fn a_restart_brings_every_remote_lease_back() {
        let (none, key) = (HashSet::new(), HashSet::from([K]));
        let restart = |forgotten, revived| Cause::Restart { forgotten, revived };
        assert!(after(leased(A, 1), false, &restart(&none, &none)).is_ok());
        assert!(after(Table::new(), false, &restart(&key, &none)).is_ok());
        assert!(after(Table::new(), false, &restart(&none, &none)).is_err());
        let local = || leased(WorkerId::LOCAL, 2);
        assert!(
            after(local(), false, &restart(&none, &none)).is_err(),
            "given to the built-in worker"
        );
        // A lease nobody had before it.
        let mut l = Ledger::default();
        let new = |l: &mut Ledger, revived| {
            l.observe(leased(A, 1), |_| false, &restart(&none, revived), 0)
        };
        assert!(new(&mut l, &none).is_err());
        assert!(new(&mut l, &key).is_ok());
    }

    #[test]
    fn only_a_current_lease_is_fetched_under() {
        let (l, _) = after(leased(B, 2), false, &returned()).expect("a return");
        assert_eq!(l.may_fetch(&K, B, 2), Ok(true));
        assert!(l.may_fetch(&K, A, 1).is_err(), "ended, not stored");
        assert!(l.may_fetch(&K, A, 2).is_err(), "another's");
        let (l, _) = after(Table::new(), true, &Cause::Nothing).expect("a commit");
        assert_eq!(l.may_fetch(&K, A, 1), Ok(false));
    }

    #[test]
    fn a_lease_never_seen_ends_only_by_its_keys_commit() {
        let mut l = Ledger::default();
        l.handed((K, A, 1), false, 0).expect("a grant");
        assert!(l.may_fetch(&K, A, 1).is_err(), "gone, and not stored");
        l.handed((K, A, 1), true, 0).expect("a grant");
        assert_eq!(l.may_fetch(&K, A, 1), Ok(false));
        assert!(l.handed((K, B, 1), true, 0).is_err(), "issued twice");
        // A live one has no end.
        let mut l = Ledger::default();
        l.observe(leased(A, 1), |_| false, &Cause::Nothing, 0)
            .expect("a grant");
        l.handed((K, A, 1), true, 0).expect("a grant");
        assert_eq!(l.why(1), None);
    }

    #[test]
    fn a_restart_starts_a_later_epoch() {
        let mut l = Ledger::default();
        assert!(l.starts_in(1).is_ok());
        l.issue(K, A, (5 << 32) | 1).expect("a token");
        assert!(l.starts_in(6).is_ok());
        assert!(l.starts_in(5).is_err());
    }

    #[test]
    fn a_crash_loses_only_what_its_step_did() {
        let other = HashSet::from([[2; 20]]);
        let counts = |rows, losses, finds| Uncounted {
            rows,
            losses,
            finds,
        };
        let since = Since {
            found: HashSet::from([K]),
            lost: other.clone(),
            kept: HashSet::from([[3; 20]]),
            made: counts(1, 1, 1),
        };
        let v = CrashView {
            unsaved: HashSet::from([K]),
            ended_since: other.clone(),
            unnamed: HashSet::from([[4; 20]]),
            named: HashMap::new(),
            uncounted: counts(1, 1, 1),
            unfound: 0,
        };
        assert!(v.explained_by(&since).is_ok());
        let with = |uncounted| CrashView {
            uncounted,
            ..v.clone()
        };
        assert!(
            with(counts(1, 0, 1)).explained_by(&since).is_err(),
            "a lease back whose loss is counted"
        );
        assert!(
            with(counts(1, 1, 0)).explained_by(&since).is_err(),
            "a lease gone whose find is counted"
        );
        let unfound = CrashView {
            unfound: 1,
            ..with(counts(1, 0, 1))
        };
        assert!(
            unfound.explained_by(&since).is_ok(),
            "stored, and neither counted"
        );
        assert!(with(counts(2, 0, 0)).explained_by(&since).is_err());
        assert!(with(counts(0, 2, 0)).explained_by(&since).is_err());
        assert!(with(counts(0, 0, 2)).explained_by(&since).is_err());
        assert!(with(counts(-1, 0, 0)).explained_by(&since).is_err());
        let older = CrashView {
            unsaved: other,
            ..v.clone()
        };
        assert!(older.explained_by(&since).is_err(), "an older lease");
        let older = CrashView {
            ended_since: HashSet::from([K]),
            ..v.clone()
        };
        assert!(older.explained_by(&since).is_err(), "one not lost since");
        let unnamed = CrashView {
            unnamed: HashSet::from([[3; 20]]),
            ..v.clone()
        };
        assert!(unnamed.explained_by(&since).is_err(), "still its holder's");
    }

    #[test]
    fn only_the_same_remote_lease_is_kept() {
        let kept = |saved, now| !kept(&saved, &now).is_empty();
        assert!(kept(leased(A, 1), leased(A, 1)));
        assert!(!kept(leased(A, 1), leased(B, 2)), "changed hands");
        assert!(!kept(leased(A, 1), leased(A, 2)), "given again");
        assert!(!kept(leased(A, 1), Table::new()), "ended");
        assert!(!kept(Table::new(), leased(A, 1)), "granted since");
        let local = || leased(WorkerId::LOCAL, 1);
        assert!(!kept(local(), local()), "its row never names a holder");
    }

    /// `A` held the key at the save and `B` when the coordinator crashed:
    /// it's the built-in worker's after the start, and `A`'s lease never
    /// comes back.
    #[test]
    fn a_key_that_changed_hands_never_goes_back() {
        let (none, key) = (HashSet::new(), HashSet::from([K]));
        let restart = Cause::Restart {
            forgotten: &key,
            revived: &none,
        };
        let moved = || {
            let (l, why) = after(leased(B, 2), false, &returned()).expect("a return");
            assert_eq!(why, [Why::Returned]);
            l
        };
        let mut l = moved();
        l.observe(leased(WorkerId::LOCAL, 3), |_| false, &restart, 2)
            .expect("a restart");
        assert_eq!(
            (l.why(1), l.why(2)),
            (Some(Why::Returned), Some(Why::Restart))
        );
        let back = moved().observe(leased(A, 1), |_| false, &restart, 2);
        assert!(back.is_err(), "the earlier lease");
    }

    #[test]
    fn only_the_last_remote_lease_may_come_back() {
        let mut l = Ledger::default();
        for (holder, token) in [(A, 1), (B, 2), (WorkerId::LOCAL, 3)] {
            l.issue(K, holder, token).expect("a token");
        }
        l.issue([2; 20], A, 4).expect("another key's");
        let back = |token| !l.may_come_back(&HashMap::from([(K, token)])).is_empty();
        assert!(back(2));
        assert!(!back(1), "another worker had the key since");
        assert!(!back(3), "the built-in worker's");
        assert!(!back(4), "another key's");
    }

    #[test]
    fn a_lease_its_holder_never_got_fails() {
        let table = leased(A, 1);
        let (none, no_loss) = (HashSet::new(), HashSet::new());
        let lost = HashSet::from([(K, 1)]);
        assert_eq!(
            stranded(&table, &HashSet::from([(A, K, 1)]), &no_loss),
            Ok(0)
        );
        assert_eq!(stranded(&table, &none, &lost), Ok(1));
        assert!(stranded(&table, &none, &no_loss).is_err());
        let others = HashSet::from([(B, K, 1), (A, K, 2)]);
        assert!(stranded(&table, &others, &no_loss).is_err());
    }

    #[test]
    fn a_lease_that_came_back_ends_anew() {
        let (none, key) = (HashSet::new(), HashSet::from([K]));
        let lease = HashSet::from([(K, 1)]);
        let (mut l, _) = after(Table::new(), false, &Cause::Losses(&lease)).expect("a loss");
        assert_eq!(l.why(1), Some(Why::Lost));
        let back = Cause::Restart {
            forgotten: &none,
            revived: &key,
        };
        l.observe(leased(A, 1), |_| false, &back, 0)
            .expect("a restart");
        assert_eq!(l.why(1), None);
    }

    #[test]
    fn a_refusal_that_changes_anything_fails() {
        let before = Shown {
            leases: leased(A, 1),
            waiting: 1,
            counts: Funnel::default(),
            sessions: 3,
            version_refused: 0,
            workers: "a, up, heard at 5".into(),
        };
        let after = Shown {
            version_refused: 2,
            ..before.clone()
        };
        assert!(refused_cleanly(&before, &after, 2).is_ok());
        assert!(refused_cleanly(&before, &after, 1).is_err(), "miscounted");
        let bad = |change: fn(&mut Shown)| {
            let mut s = after.clone();
            change(&mut s);
            assert!(refused_cleanly(&before, &s, 2).is_err(), "{s:?}");
        };
        bad(|s| s.leases = Table::new());
        bad(|s| s.leases = leased(A, 2));
        bad(|s| s.waiting = 0);
        bad(|s| s.counts.lost = 1);
        bad(|s| s.sessions = 4);
        bad(|s| s.counts.stored = 1);
        bad(|s| s.counts.harvested = 1);
        bad(|s| s.workers = "a, up, heard at 6".into());
    }

    #[test]
    fn an_older_worker_told_a_wrong_count_fails() {
        let listed = HashSet::from([(K, 1), ([2; 20], 2)]);
        let both = Table::from([(K, (A, 1)), ([2; 20], (A, 2))]);
        let one = leased(A, 1);
        let told = |worker, before, after, n| told_right(worker, &listed, before, after, n, 0);
        assert!(told(A, &both, &both, 0).is_ok());
        assert!(told(A, &one, &one, 1).is_ok());
        assert!(told(A, &both, &one, 1).is_ok(), "ended meanwhile");
        assert!(told(A, &both, &one, 2).is_err(), "more than had");
        assert!(told(A, &one, &one, 0).is_err(), "not told");
        assert!(told(A, &both, &both, 1).is_err(), "none had");
        assert!(told(B, &both, &both, 0).is_err(), "another's");
        assert!(told_right(A, &listed, &one, &one, 1, 1).is_err(), "named");
    }

    #[test]
    fn a_refusal_that_costs_a_lease_fails() {
        let ok = |skew, kept, why, lost| after_refusal(skew, kept, why, lost).is_ok();
        for skew in [Skew::Live, Skew::Away] {
            assert!(ok(skew, true, None, false));
            assert!(ok(skew, false, Some(Why::Stored), false));
            assert!(!ok(skew, false, Some(Why::Expired), false));
            assert!(!ok(skew, false, None, false));
        }
        assert!(!ok(Skew::Away, false, Some(Why::Returned), false));
        assert!(ok(Skew::Away, false, Some(Why::Returned), true));
        assert!(!ok(Skew::Live, false, Some(Why::Returned), true));
        assert!(ok(Skew::Silent, false, Some(Why::Expired), false));
        assert!(!ok(Skew::Silent, true, None, false), "renewed");
    }

    #[test]
    fn only_an_older_worker_is_excused_for_an_ended_lease() {
        let (l, _) = after(leased(B, 2), false, &returned()).expect("a return");
        assert!(l.untold(MINOR_ENDED - 1, 1));
        assert!(!l.untold(MINOR_ENDED, 1), "it was told");
        assert!(!l.untold(MINOR_ENDED - 1, 2), "a live lease");
        assert!(!l.untold(MINOR_ENDED - 1, 3), "no end on record");
        let (l, _) = after(Table::new(), true, &Cause::Nothing).expect("a commit");
        assert!(!l.untold(MINOR_ENDED - 1, 1), "stored");
    }

    #[test]
    fn a_key_that_ended_wrong_fails() {
        let stored = HashSet::from([K]);
        assert!(ended_right(&[(K, true), ([2; 20], false)], &stored).is_ok());
        assert!(ended_right(&[(K, false)], &stored).is_err());
        assert!(ended_right(&[([2; 20], true)], &stored).is_err());
    }

    fn returned() -> Cause<'static> {
        static NONE: std::sync::LazyLock<HashSet<(Hash, u64)>> =
            std::sync::LazyLock::new(HashSet::new);
        Cause::Connect {
            worker: A,
            listed: &NONE,
        }
    }

    #[test]
    fn a_second_fetch_needs_the_first_leases_recorded_end() {
        let (l, _) = after(leased(B, 2), false, &returned()).expect("a return");
        assert!(l.double_fetches(&[fetch(0, 1), fetch(1, 2)]).is_empty());
        // Before the end was recorded (at log length 1).
        assert_eq!(l.double_fetches(&[fetch(1, 2), fetch(0, 1)]).len(), 1);
        // One lease fetched twice, and a lease that never ended.
        assert_eq!(l.double_fetches(&[fetch(0, 1), fetch(0, 1)]).len(), 1);
        assert_eq!(l.double_fetches(&[fetch(0, 2), fetch(1, 3)]).len(), 1);
        // The key was stored: nothing excuses fetching it again.
        let (l, _) = after(Table::new(), true, &Cause::Nothing).expect("a commit");
        assert_eq!(l.double_fetches(&[fetch(0, 1), fetch(1, 2)]).len(), 1);
    }

    #[test]
    fn a_token_is_issued_once() {
        let mut l = Ledger::default();
        assert!(l.issue(K, A, 1).is_ok());
        assert!(l.issue(K, A, 1).is_ok(), "the same lease seen again");
        assert!(l.issue(K, B, 1).is_err(), "another holder");
        assert!(l.issue([2; 20], A, 1).is_err(), "another key");
    }

    #[test]
    fn the_coordinators_expiry_count_must_match() {
        let seen = [Why::Expired, Why::Stored];
        assert!(expiries_agree(&seen, 0).is_err(), "one uncounted");
        assert!(expiries_agree(&seen, 1).is_ok());
        assert!(expiries_agree(&seen, 2).is_ok());
        assert!(expiries_agree(&seen, 3).is_err(), "one unseen");
    }

    #[test]
    fn only_exact_counts_that_add_up_pass() {
        let f = Funnel {
            harvested: 10,
            stored: 5,
            lost: 2,
            late: 1,
            in_flight: 4,
        };
        let m = Made {
            finds: 10,
            rows: 5,
            losses: 2,
        };
        assert!(counted_once(&f, &m));
        // Any gap at all, either way.
        for in_flight in [3, 5] {
            assert!(!counted_once(&Funnel { in_flight, ..f }, &m));
        }
        // A row counted twice, a find counted twice, and both, which the
        // identity alone would miss.
        let (stored, harvested) = (f.stored + 1, f.harvested + 1);
        assert!(!counted_once(&Funnel { stored, ..f }, &m));
        assert!(!counted_once(&Funnel { harvested, ..f }, &m));
        let both = Funnel {
            stored,
            harvested,
            ..f
        };
        assert!(!counted_once(&both, &m));
    }

    #[test]
    fn a_stale_message_that_counts_fails() {
        assert!(all_stale((3, 2), (3, 2), 0).is_ok());
        assert!(all_stale((3, 2), (2, 2), 0).is_err(), "a report taken");
        assert!(all_stale((3, 2), (3, 1), 0).is_err(), "a record taken");
        assert!(all_stale((3, 2), (4, 2), 0).is_err(), "a live one refused");
        assert!(all_stale((3, 2), (3, 2), 1).is_err(), "counted and stored");
    }

    #[test]
    fn a_replay_counted_twice_fails() {
        assert!(replayed_once(2, 0, 2).is_ok());
        assert!(replayed_once(2, 2, 0).is_err());
        assert!(replayed_once(2, 0, 1).is_err(), "one record lost");
    }
}
