//! Everything the coordinator holds that a worker could change: every row
//! of every table in its store, and every lease. "Nothing changed" is this
//! compared whole, not counts.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

use lodestar_cluster::LeaseAuthority;
use lodestar_store::rusqlite::types::ValueRef;

use super::chaos::check::Funnel;
use super::chaos::coord::{Coord, reader};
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
            let mut s = (c.prepare(&format!("SELECT * FROM \"{t}\""))).expect("a table");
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

    /// What's there once the store has counted every key: the funnel
    /// reconciles, and it's the same for [`STILL`] looks in a row. A caller
    /// that sent results waits until they're read first ([`Taken`]).
    pub async fn settled(coord: &Coord) -> Result<State, String> {
        let (db, a) = (coord.db.clone(), coord.authority());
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
