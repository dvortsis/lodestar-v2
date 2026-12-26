//! M8-CHAOS-1's coordinator on a tokio runtime of its own, so it can
//! crash: the runtime is dropped with everything on it, and nothing is
//! saved, flushed or stopped. That's a killed process, not a lost power
//! supply: a store write already running on a blocking thread finishes.

use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Weak};

use lodestar_cluster::{Clock, ClusterServer, LeaseAuthority};
use lodestar_store::{Store, StoreConfig};
use tokio::runtime::Runtime;

use super::TTL_SECS;
use super::chaos::coord::{Coord, Swarm};
use super::chaos::{DEADLINE, wait_until};

pub struct Running {
    rt: Runtime,
    pub coord: Coord,
    swarm: Arc<Swarm>,
}

impl Running {
    pub async fn start(dir: &Path, clock: Arc<dyn Clock>, swarm: Arc<Swarm>) -> Running {
        let rt = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("the coordinator's runtime");
        let (dir, s) = (dir.to_path_buf(), swarm.clone());
        let coord = rt
            .spawn(async move { Coord::start(&dir, clock, TTL_SECS, s).await })
            .await
            .expect("the coordinator starts");
        Running { rt, coord, swarm }
    }

    /// Runs `f` on the coordinator's own runtime, so whatever it spawns
    /// ends with it.
    pub async fn on<T: Send + 'static>(&self, f: impl Future<Output = T> + Send + 'static) -> T {
        self.rt.spawn(f).await.expect("the coordinator's task")
    }

    /// Clean: M8-CHAOS-1's stop, then the runtime.
    pub async fn stop(self) -> Result<(), String> {
        let Running { rt, coord, swarm } = self;
        let gone = Gone::of(&coord);
        rt.spawn(coord.stop()).await.expect("a clean stop");
        end(rt, &swarm, gone, None).await
    }

    /// The crash. Returns once nothing of the old coordinator is left that
    /// could still write to its store.
    pub async fn crash(self) -> Result<(), String> {
        self.crash_holding(None).await
    }

    /// The crash, while `lock` keeps the store from being written: nothing
    /// the coordinator had yet to write gets in on its way out.
    pub async fn crash_holding(self, lock: Option<Store>) -> Result<(), String> {
        let Running { rt, coord, swarm } = self;
        let gone = Gone::of(&coord);
        // Its handles only: the tasks behind them end with the runtime.
        drop(coord);
        end(rt, &swarm, gone, lock).await
    }
}

/// What must be gone before the store is opened again.
struct Gone {
    db: PathBuf,
    server: Weak<ClusterServer>,
    authority: Weak<LeaseAuthority>,
}

impl Gone {
    fn of(c: &Coord) -> Gone {
        Gone {
            db: c.db.clone(),
            server: Arc::downgrade(&c.server),
            authority: Arc::downgrade(&c.authority()),
        }
    }
}

async fn end(rt: Runtime, swarm: &Swarm, gone: Gone, lock: Option<Store>) -> Result<(), String> {
    // Drops every task at its next await and waits for the blocking work
    // under way (up to the deadline; what's checked below is that it ended).
    tokio::task::spawn_blocking(move || rt.shutdown_timeout(DEADLINE))
        .await
        .expect("the runtime's end");
    drop(lock);
    *swarm.authority.lock().unwrap_or_else(|e| e.into_inner()) = None;
    wait_until("the old coordinator to be gone", DEADLINE, || {
        let left = (
            gone.server.strong_count(),
            gone.authority.strong_count(),
            !closed(&gone.db),
        );
        (left == (0, 0, false), left)
    })
    .await
    .map(drop)
    .map_err(|e| format!("{e} (server, authority, store still open)"))
}

/// Whether nobody has the store open: SQLite removes the write-ahead log
/// only when the last connection to a database closes, a reader's
/// included, so it's still there after a connection of ours closes if
/// anyone else's is open.
pub fn closed(db: &Path) -> bool {
    let Ok(probe) = Store::open(db, StoreConfig::default()) else {
        return false;
    };
    drop(probe);
    let mut wal = db.as_os_str().to_owned();
    wal.push("-wal");
    !Path::new(&wal).exists()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The proof a crash rests on: an open connection, a reader's or a
    /// writer's, is noticed.
    #[test]
    fn a_store_someone_holds_open_is_not_closed() {
        let dir = super::super::Folder::new("closed");
        let db = dir.0.join("lodestar.db");
        let writer = Store::open(&db, StoreConfig::default()).expect("a store");
        assert!(!closed(&db), "a writer");
        let reader = Store::open_reader(&db, StoreConfig::default()).expect("a reader");
        drop(writer);
        assert!(!closed(&db), "a reader");
        drop(reader);
        assert!(closed(&db), "nobody");
    }
}
