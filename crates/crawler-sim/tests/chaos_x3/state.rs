//! Everything the coordinator holds that a worker could change: every row
//! of every table in its store, and every lease. "Nothing changed" is this
//! compared whole, not counts.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use lodestar_cluster::LeaseAuthority;
use lodestar_store::rusqlite::types::ValueRef;
use lodestar_store::{CORE_SEEN_KEY, PACK_SCAN_COVERED_KEY};

use super::chaos::check::Funnel;
use super::chaos::coord::{Coord, OWED, reader};
use super::chaos::{DEADLINE, wait_until};

#[derive(Clone, PartialEq, Eq)]
pub struct State {
    /// Each table's rows, sorted.
    tables: BTreeMap<String, Vec<String>>,
    /// The leases held by remote workers, sorted, and how many keys are
    /// held in all and waiting for a holder.
    leases: Vec<String>,
    held: usize,
    pending: usize,
}

impl std::fmt::Debug for State {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let rows: usize = self.tables.values().map(Vec::len).sum();
        write!(
            f,
            "{} tables, {rows} rows, {} remote leases, {} held, {} waiting",
            self.tables.len(),
            self.leases.len(),
            self.held,
            self.pending
        )
    }
}

fn rows(db: &Path) -> BTreeMap<String, Vec<String>> {
    let store = reader(db);
    let c = store.connection();
    let names: Vec<String> = c
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .and_then(|mut s| s.query_map([], |r| r.get(0))?.collect())
        .expect("the tables");
    names
        .into_iter()
        .map(|t| {
            // The counts the harness makes itself aren't the coordinator's.
            let but = match t.as_str() {
                "rollup_hour" => format!(" WHERE metric != {OWED}"),
                _ => String::new(),
            };
            let mut s = (c.prepare(&format!("SELECT * FROM \"{t}\"{but}"))).expect("a table");
            let n = s.column_count();
            let mut out: Vec<String> = s
                .query_map([], |r| {
                    let cell = |i| {
                        Ok(match r.get_ref(i)? {
                            ValueRef::Null => "null".to_owned(),
                            ValueRef::Integer(v) => v.to_string(),
                            ValueRef::Real(v) => v.to_string(),
                            ValueRef::Text(v) => String::from_utf8_lossy(v).into_owned(),
                            ValueRef::Blob(v) => {
                                v.iter().map(|b| format!("{b:02x}")).collect::<String>()
                            }
                        })
                    };
                    (0..n)
                        .map(cell)
                        .collect::<Result<Vec<_>, _>>()
                        .map(|v| v.join("|"))
                })
                .and_then(Iterator::collect)
                .expect("its rows");
            out.sort();
            (t, out)
        })
        .collect()
}

/// Whether the writer's own marks have caught up with the torrents: up to
/// where they were judged by this build's core filter, and the pack rules
/// they were judged under. It moves them after a commit, in a write of
/// their own.
fn marked(db: &Path) -> bool {
    let store = reader(db);
    (store.connection())
        .query_row(
            "SELECT coalesce((SELECT value FROM settings WHERE key = ?1), -1)
                 >= (SELECT coalesce(max(id), 0) FROM torrents)
                 AND EXISTS (SELECT 1 FROM settings WHERE key = ?2)",
            [CORE_SEEN_KEY, PACK_SCAN_COVERED_KEY],
            |r| r.get(0),
        )
        .expect("the marks")
}

impl State {
    pub fn read(db: &Path, a: &LeaseAuthority) -> State {
        let mut leases: Vec<String> = (a.outstanding_remote().iter())
            .map(|o| format!("{o:?}"))
            .collect();
        leases.sort();
        State {
            tables: rows(db),
            leases,
            held: a.len(),
            pending: a.pending(),
        }
    }

    /// What's there once the writer has written all it owed ([`Coord::written`]) and
    /// moved its marks ([`marked`]), the funnel reconciles, and it's the
    /// same for [`STILL`] looks in a row. Being still isn't enough: a disk
    /// that stalls between two writes looks settled for as long as it
    /// stalls. A caller that sent results waits until they're read first
    /// ([`Taken`]).
    pub async fn settled(coord: &Coord) -> Result<State, String> {
        let (db, a) = (coord.db.clone(), coord.authority());
        coord.written().await?;
        wait_until("the writer's marks to catch up", DEADLINE, || {
            let done = marked(&db);
            (done, done)
        })
        .await?;
        wait_until("the funnel to reconcile", DEADLINE, || {
            let f = Funnel::read(&db, &a);
            (f.reconciles(), f)
        })
        .await?;
        let mut last = State::read(&db, &a);
        let mut same = 0;
        wait_until("the store to settle", DEADLINE, || {
            let now = State::read(&db, &a);
            same = if now == last { same + 1 } else { 0 };
            last = now;
            (same >= STILL, same)
        })
        .await?;
        Ok(last)
    }

    /// Settles again and compares: `Err` names each change.
    pub async fn unchanged(&self, coord: &Coord, after: &str) -> Result<(), String> {
        let now = State::settled(coord).await?;
        super::ensure(*self == now, || {
            format!("{after} changed {:#?}", self.changes(&now))
        })
    }

    /// For the message alone: [`unchanged`](Self::unchanged) compares whole.
    fn changes(&self, now: &State) -> Vec<String> {
        let mut out = Vec::new();
        let none = Vec::new();
        for t in self.tables.keys().chain(now.tables.keys()) {
            let (a, b) = (
                self.tables.get(t).unwrap_or(&none),
                now.tables.get(t).unwrap_or(&none),
            );
            if a != b {
                out.extend(
                    a.iter()
                        .filter(|r| !b.contains(r))
                        .map(|r| format!("{t} - {r}")),
                );
                out.extend(
                    b.iter()
                        .filter(|r| !a.contains(r))
                        .map(|r| format!("{t} + {r}")),
                );
                if a.len() != b.len() {
                    out.push(format!("{t}: {} rows, then {}", a.len(), b.len()));
                }
            }
        }
        if self.leases != now.leases {
            out.push(format!("leases {:?}, then {:?}", self.leases, now.leases));
        }
        if (self.held, self.pending) != (now.held, now.pending) {
            out.push(format!(
                "{} held and {} waiting, then {} and {}",
                self.held, self.pending, now.held, now.pending
            ));
        }
        out.sort();
        out.dedup();
        out
    }
}

/// How much of what workers sent the intake has read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Taken {
    pub records: u64,
    /// Payloads that hold no records: undecodable, or counters.
    pub others: u64,
}

impl Taken {
    pub fn now(coord: &Coord) -> Taken {
        let s = coord.remote().stats.clone();
        let n = |c: &AtomicU64| c.load(Ordering::Acquire);
        Taken {
            records: n(&s.records),
            others: n(&s.undecodable) + n(&s.counters) + n(&s.counters_refused),
        }
    }

    /// Waits until `more` was read on top of `self`.
    pub async fn and(self, coord: &Coord, more: Taken) -> Result<(), String> {
        let want = Taken {
            records: self.records + more.records,
            others: self.others + more.others,
        };
        wait_until("what was sent to be read", DEADLINE, || {
            let now = Taken::now(coord);
            let done = now.records >= want.records && now.others >= want.others;
            (done, (now, want))
        })
        .await
        .map(drop)
    }
}

/// Equal looks in a row, 10 ms or more apart: the writer flushes every
/// 50 ms here.
const STILL: usize = 20;

#[cfg(test)]
mod tests {
    use lodestar_cluster::WorkerId;
    use lodestar_store::{Store, StoreConfig};

    use super::super::{Base, keys, prep};
    use super::*;

    async fn base(name: &str) -> Base {
        let scratch = super::super::Folder::new(&format!("{name}-prep"));
        Base::start(name, &keys(&prep(&scratch), name, 1)).await
    }

    /// A count for `worker`, as the intake makes one for a lease.
    fn count(coord: &Coord, worker: WorkerId) {
        let rollups = coord.pipeline.monitor().rollups().clone();
        rollups.add_dim(0, lodestar_pipeline::metric::WORKER_LEASES, worker.0, 2, 1);
    }

    /// A row written for a worker after its revoke is a change, however late.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_revoked_workers_late_change_is_seen() {
        let base = base("late-change").await;
        let w = base.worker(0).await.expect("a worker");
        let revoked = base.server().revoke_worker(w.id).await;
        revoked.expect("the revoke");
        let before = State::settled(base.coord()).await.expect("a state");
        (before.unchanged(base.coord(), "nothing").await).expect("no change");
        count(base.coord(), w.id);
        let e = (before.unchanged(base.coord(), "a revoked worker").await).expect_err("a change");
        assert!(e.starts_with("a revoked worker changed"), "{e}");
        assert!(e.contains("rollup_hour + 0|"), "{e}");
        drop(w);
        base.stop().await;
    }

    /// A store that stands still because its writer can't write isn't
    /// settled: what the writer owes is in the state once it can.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stalled_store_isnt_settled() {
        let base = base("stalled").await;
        let before = State::settled(base.coord()).await.expect("a state");
        let db = base.coord().db.clone();
        let blocker = Store::open(&db, StoreConfig::default()).expect("a store");
        let sql = |s| blocker.connection().execute_batch(s).expect(s);
        sql("BEGIN IMMEDIATE");
        count(base.coord(), WorkerId(7));
        let a = base.coord().authority();
        let still = async {
            // Longer than a store that's only been still for a while takes.
            let (mut same, mut looks) = (true, 0);
            wait_until("a still store", DEADLINE, || {
                same &= State::read(&db, &a) == before;
                looks += 1;
                (looks > 2 * STILL, looks)
            })
            .await
            .expect("its looks");
            assert!(same, "the store wasn't still");
        };
        let mut settled = Box::pin(State::settled(base.coord()));
        tokio::select! {
            _ = &mut settled => panic!("a stalled store was taken as settled"),
            () = still => {}
        }
        sql("ROLLBACK");
        let after = settled.as_mut().await.expect("a state");
        drop(settled);
        assert!(after != before, "the late count isn't in the state");
        base.stop().await;
    }
}
