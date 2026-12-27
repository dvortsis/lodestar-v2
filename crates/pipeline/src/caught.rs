//! Keeping a panic (a bug) to what it was doing, so the stage it happened
//! in goes on.
//!
//! The writer's store goes into each of its steps on the blocking pool, and
//! each hands it back even when it panics:
//! - **Judging text panics:** [`judged`]. The caller holds what it judged,
//!   as what can't be judged at all is held ([`cannot_judge`]).
//! - **Anything else in a step panics:** [`step`]. The step fails as with
//!   a store error ([`lodestar_store::Error::Panicked`]), its open
//!   transaction rolled back.

use std::panic::{AssertUnwindSafe, catch_unwind};

use lodestar_filter::{Action, Engine, Verdict};
use lodestar_store::{Error, Store};

/// Runs `f` and catches its panic. What judging keeps on this thread from
/// one judgment to the next is dropped then: the next one never reads what
/// this one was writing.
pub(crate) fn unwound<T>(f: impl FnOnce() -> T) -> std::thread::Result<T> {
    catch_unwind(AssertUnwindSafe(f)).inspect_err(|_| {
        lodestar_filter::memory::start_over();
        #[cfg(test)]
        tests::STARTED_OVER.with(|n| n.set(n.get() + 1));
    })
}

/// Runs a judgment of `what`: `None` when it panicked, which is logged by
/// `what` alone. The caller then holds what it was judging.
pub(crate) fn judged<T>(what: &'static str, f: impl FnOnce() -> T) -> Option<T> {
    unwound(f).inspect_err(|_| crashed(what)).ok()
}

/// Logs that judging `what` panicked: once for what's judged as one, however
/// many of its parts did.
pub(crate) fn crashed(what: &'static str) {
    #[cfg(test)]
    tests::LOGGED.with(|n| n.set(n.get() + 1));
    lodestar_log::log_event!(crate::log_events::JUDGE_CRASHED, what = what);
}

/// What holds something under `hashes` whose judging failed: the hash
/// lists' own hold on it, which needs no text, else CS-0a, as for one too
/// large to judge.
pub(crate) fn cannot_judge(engine: &Engine, hashes: &[[u8; 20]]) -> Verdict {
    let listed = engine
        .blocked_hash(hashes)
        .filter(|d| matches!(d.action, Action::Drop | Action::Quarantine));
    Verdict {
        decision: Some(listed.unwrap_or_else(|| engine.unjudgeable())),
        shadow: Vec::new(),
    }
}

/// Runs one step of the writer's on `store`. A panic in it fails the step
/// alone: a transaction it left open is rolled back, and the caller goes on
/// as after any store error.
pub(crate) fn step<T>(
    store: &mut Store,
    name: &'static str,
    f: impl FnOnce(&mut Store) -> Result<T, Error>,
) -> Result<T, Error> {
    unwound(|| {
        #[cfg(test)]
        tests::crash(store, name);
        f(store)
    })
    .unwrap_or_else(|_| {
        // The transaction's own guard has rolled it back; this is for one
        // opened without a guard.
        let conn = store.connection();
        if !conn.is_autocommit() {
            let _ = conn.execute_batch("ROLLBACK");
        }
        lodestar_log::log_event!(crate::log_events::WRITER_STEP_CRASHED, step = name);
        Err(Error::Panicked)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    thread_local! {
        /// How often this thread's judging state was started over, and how
        /// often a judgment's panic was logged on it.
        pub(super) static STARTED_OVER: Cell<usize> = const { Cell::new(0) };
        pub(super) static LOGGED: Cell<usize> = const { Cell::new(0) };
    }

    /// The log lines of judgments that panicked while `f` ran, on this
    /// thread.
    pub(crate) fn logged<T>(f: impl FnOnce() -> T) -> (T, usize) {
        let before = LOGGED.with(Cell::get);
        let out = f();
        (out, LOGGED.with(Cell::get) - before)
    }

    /// What judging keeps on its thread is dropped after a panic, and only
    /// then.
    #[test]
    fn a_panic_starts_the_threads_judging_over() {
        let n = || STARTED_OVER.with(Cell::get);
        let before = n();
        assert!(super::unwound(|| 1).is_ok());
        assert_eq!(n(), before);
        assert!(super::unwound(|| panic!("injected")).is_err());
        assert_eq!(n(), before + 1);
    }

    /// What can't be judged is held by a list its hash is on, before CS-0a.
    #[test]
    fn a_listed_hash_holds_what_cannot_be_judged() {
        use lodestar_filter::{Action, CoreRule, Origin, RuleRef};
        let (listed, other) = ([7; 20], [8; 20]);
        let mut e = (*crate::default_filter().current()).clone();
        let of = |e: &lodestar_filter::Engine, h: [u8; 20]| {
            let d = super::cannot_judge(e, &[h]).decision.unwrap();
            (d.rule, d.action)
        };
        let unread = (RuleRef::Core(CoreRule::Cs0a), Action::Quarantine);
        assert_eq!(of(&e, listed), unread);
        e.core.cs.add_hash(listed, Origin::Imported);
        let held = of(&e, listed);
        assert_eq!(held.1, Action::Drop);
        assert_ne!(held.0, unread.0);
        assert_eq!(of(&e, other), unread);
    }

    /// A step's panic leaves nothing of what it wrote, and the store takes
    /// the next write.
    #[test]
    fn a_step_that_panics_is_rolled_back() {
        use lodestar_store::{Store, StoreConfig};
        let mut store = Store::open_in_memory(StoreConfig::default()).unwrap();
        for guarded in [true, false] {
            let r = super::step(&mut store, "test", |store| -> Result<(), _> {
                let conn = store.connection();
                let write = "CREATE TABLE half (x)";
                if guarded {
                    let tx = conn.unchecked_transaction()?;
                    tx.execute(write, [])?;
                    panic!("injected");
                }
                conn.execute_batch("BEGIN")?;
                conn.execute(write, [])?;
                panic!("injected");
            });
            assert!(matches!(r, Err(lodestar_store::Error::Panicked)));
            assert!(store.connection().is_autocommit());
        }
        // Nothing of it is left, and the next write lands.
        let conn = store.connection();
        conn.execute("CREATE TABLE half (x)", []).unwrap();
    }

    /// A step that panics on the store in this file, `left` times, after
    /// `fine` times that don't.
    struct Crash {
        path: PathBuf,
        name: &'static str,
        fine: usize,
        left: usize,
    }

    static CRASHES: Mutex<Vec<Crash>> = Mutex::new(Vec::new());

    /// The next `times` steps called `name` on the store at `path` panic.
    pub(crate) fn crash_on(path: &Path, name: &'static str, times: usize) {
        let mut all = CRASHES.lock().unwrap_or_else(|e| e.into_inner());
        all.push(Crash {
            path: path.to_owned(),
            name,
            fine: 0,
            left: times,
        });
    }

    /// [`crash_on`] once, after `fine` times that don't panic.
    pub(crate) fn crash_after(path: &Path, name: &'static str, fine: usize) {
        crash_on(path, name, 1);
        let mut all = CRASHES.lock().unwrap_or_else(|e| e.into_inner());
        all.last_mut().unwrap().fine = fine;
    }

    /// How many are still to come.
    pub(crate) fn left(path: &Path, name: &'static str) -> usize {
        let all = CRASHES.lock().unwrap_or_else(|e| e.into_inner());
        let of = all.iter().filter(|c| c.path == path && c.name == name);
        of.map(|c| c.left).sum()
    }

    /// Panics when `name` is due on this store: at a step's start, or where
    /// it's called.
    pub(crate) fn crash(store: &lodestar_store::Store, name: &'static str) {
        let due = {
            let mut all = CRASHES.lock().unwrap_or_else(|e| e.into_inner());
            let Some((path, _)) = store.reopen_args().filter(|_| !all.is_empty()) else {
                return;
            };
            let mut due = all.iter_mut().filter(|c| c.path == path && c.name == name);
            match due.find(|c| c.left > 0) {
                Some(c) if c.fine > 0 => {
                    c.fine -= 1;
                    false
                }
                Some(c) => {
                    c.left -= 1;
                    true
                }
                None => false,
            }
        };
        assert!(!due, "injected");
    }
}
