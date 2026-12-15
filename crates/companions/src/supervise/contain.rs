//! Keeps everything a companion starts inside the process that supervises
//! it (Linux).
//!
//! - **Subreaper.** [`start`] makes the supervising process a child
//!   subreaper (`PR_SET_CHILD_SUBREAPER`). The kernel then gives any
//!   process whose parent exits to the nearest living subreaper, so nothing
//!   a companion starts, however it forks or whatever session it makes,
//!   leaves this process's subtree while this process lives. Once its
//!   parent is gone it is this process's own child.
//! - **Leaders.** Every companion this process starts is registered here
//!   ([`Spawning`]) with its start time, under the same lock a sweep holds,
//!   so a sweep never sees a just-started companion as a stray.
//! - **Sweep** ([`sweep`]). Every direct child of this process that isn't a
//!   registered companion is a stray: killed through a pidfd, then reaped
//!   through the same pidfd. A direct child that isn't reaped yet keeps its
//!   pid, so no pid here can belong to another process. Only this
//!   process's own children are ever signalled or waited on, and only by
//!   their own pid or pidfd, never with a wait-any, so Tokio's waits on
//!   the companions themselves are never raced.
//!
//! **The contract.** A process that runs a contained supervisor starts
//! other processes only through it: any other child of it would be taken
//! for a stray. Lodestar's work child does (the decisions file of
//! X-sec-S6-17 lists how that was checked). Test binaries start unrelated
//! processes side by side, so containment is off under the `testing`
//! feature ([`ENABLED`]), and the tests that check it turn it on
//! ([`enable`]) in a binary of their own.
//!
//! Other platforms: Windows uses CMP-4b's Job Object, and the rest have no
//! containment; every function here does nothing there.

use std::time::Duration;

/// Whether supervisors contain what companions start. The only switch:
/// off on other platforms and in builds with the `testing` feature, which
/// no shipped build enables (`Cargo.toml`).
pub const ENABLED: bool = cfg!(target_os = "linux") && !cfg!(feature = "testing");

/// How long a sweep may take; past it, it reports strays left.
pub const SWEEP_WAIT: Duration = Duration::from_secs(5);

/// What a sweep did.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct Swept {
    /// Strays killed and reaped.
    pub reaped: usize,
    /// Strays left at the deadline.
    pub left: usize,
}

impl Swept {
    pub fn complete(&self) -> bool {
        self.left == 0
    }
}

/// A companion that couldn't be registered (its start time couldn't be
/// read): it must not run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unregistered;

#[cfg(target_os = "linux")]
pub use linux::*;

#[cfg(not(target_os = "linux"))]
mod other {
    use super::Swept;
    use std::time::Duration;

    /// Nothing to contain on this platform.
    pub fn start() -> bool {
        false
    }

    pub fn is_on() -> bool {
        false
    }

    pub fn sweep(_: Duration) -> Swept {
        Swept::default()
    }

    pub fn reap_exited() -> usize {
        0
    }

    /// Nothing is registered on this platform.
    #[derive(Debug)]
    pub struct Spawning(());

    impl Spawning {
        pub fn begin() -> Spawning {
            Spawning(())
        }

        pub fn register(self, _: u32) -> Result<Leader, super::Unregistered> {
            Ok(Leader(()))
        }
    }

    #[derive(Debug)]
    pub struct Leader(());

    impl Leader {
        pub fn reaped(self) {}

        pub fn gone(&self) -> bool {
            true
        }

        pub fn kill(&self) {}
    }
}

#[cfg(not(target_os = "linux"))]
pub use other::*;

#[cfg(target_os = "linux")]
mod linux {
    use std::collections::BTreeMap;
    use std::fs;
    use std::io;
    use std::os::fd::{AsFd, OwnedFd};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Mutex, MutexGuard, PoisonError};
    use std::time::{Duration, Instant};

    use rustix::io::Errno;
    use rustix::process::{
        Pid, PidfdFlags, Signal, WaitId, WaitIdOptions, WaitOptions, pidfd_open, pidfd_send_signal,
        waitid, waitpid,
    };

    use super::{ENABLED, Swept, Unregistered};

    /// The companions this process started and hasn't seen reaped: pid to
    /// start time (clock ticks since boot). An entry goes only once its pid
    /// is seen gone or naming a process with another start time; a read
    /// that fails keeps it.
    struct Leaders {
        by_pid: BTreeMap<u32, u64>,
    }

    static LEADERS: Mutex<Leaders> = Mutex::new(Leaders {
        by_pid: BTreeMap::new(),
    });

    /// One sweep at a time, so a child is only ever reaped by the sweep
    /// that killed it. Taken ahead of [`LEADERS`], never the other way.
    static SWEEPS: Mutex<()> = Mutex::new(());

    /// Set by [`enable`] (tests) or [`start`].
    static FORCED: AtomicBool = AtomicBool::new(false);
    static STARTED: AtomicBool = AtomicBool::new(false);

    fn leaders() -> MutexGuard<'static, Leaders> {
        LEADERS.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Turns containment on in this process, for the tests that check it.
    #[cfg(any(test, feature = "testing"))]
    pub fn enable() {
        FORCED.store(true, Ordering::SeqCst);
    }

    /// Whether this process contains what companions start.
    pub fn is_on() -> bool {
        ENABLED || FORCED.load(Ordering::SeqCst)
    }

    /// Makes this process a child subreaper, once. Whether it is one:
    /// `false` when containment is off or the kernel refused (sweeps then
    /// cover this process's direct children only).
    pub fn start() -> bool {
        if !is_on() {
            return false;
        }
        if STARTED.load(Ordering::SeqCst) {
            return true;
        }
        let ok = rustix::process::set_child_subreaper(Some(rustix::process::getpid())).is_ok();
        STARTED.store(ok, Ordering::SeqCst);
        ok
    }

    /// Holds the registry from just ahead of a companion's spawn until
    /// it's registered, so no sweep runs in between.
    #[allow(missing_debug_implementations)] // holds a lock guard
    pub struct Spawning(Option<MutexGuard<'static, Leaders>>);

    impl Spawning {
        pub fn begin() -> Spawning {
            Spawning(is_on().then(leaders))
        }

        /// Registers the companion just started, `pid` (this process's own
        /// child, not reaped), and lets sweeps run again. `Err` when its
        /// start time can't be read: it can't be registered, so it must
        /// not run.
        pub fn register(mut self, pid: u32) -> Result<Leader, Unregistered> {
            let Some(mut held) = self.0.take() else {
                return Ok(Leader(None));
            };
            match seen(pid) {
                Seen::Is { start, .. } => {
                    held.by_pid.insert(pid, start);
                    Ok(Leader(Some((pid, start))))
                }
                Seen::Gone | Seen::Unknown => Err(Unregistered),
            }
        }
    }

    /// A registered companion. [`Leader::reaped`] removes it once its own
    /// wait has collected it. Dropped otherwise (its wait was abandoned),
    /// the entry stays until its pid is gone or names another process, so
    /// the pending reap is never taken from its owner.
    #[derive(Debug)]
    pub struct Leader(Option<(u32, u64)>);

    impl Leader {
        /// Its wait has collected it (or it's [`Leader::gone`]): the entry
        /// goes.
        pub fn reaped(mut self) {
            if let Some((pid, start)) = self.0.take() {
                let mut l = leaders();
                if l.by_pid.get(&pid) == Some(&start) {
                    l.by_pid.remove(&pid);
                }
            }
        }

        /// Whether the process is seen gone (or its pid names another
        /// process). A read that fails says it isn't.
        pub fn gone(&self) -> bool {
            self.0.is_none_or(|(pid, start)| !keep(seen(pid), start))
        }

        /// SIGKILL through a pidfd, once the pid is checked to be the same
        /// process.
        pub fn kill(&self) {
            let Some((pid, start)) = self.0 else { return };
            let Some(p) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
                return;
            };
            if let Ok(fd) = pidfd_open(p, PidfdFlags::empty())
                && matches!(seen(pid), Seen::Is { start: s, .. } if s == start)
            {
                let _ = pidfd_send_signal(&fd, Signal::KILL);
            }
        }
    }

    /// Whether a registry entry with `start` stays, given what was seen
    /// of its pid: only a pid seen gone, or seen with another start time,
    /// ends it.
    fn keep(seen: Seen, start: u64) -> bool {
        match seen {
            Seen::Gone => false,
            Seen::Unknown => true,
            Seen::Is { start: s, .. } => s == start,
        }
    }

    /// Kills and reaps every stray: a direct child of this process that
    /// isn't a registered companion. Passes repeat until one finds none or
    /// `wait` has passed. Anything it can't read counts as a stray left,
    /// so an unreadable `/proc` never reads as complete. Blocks; does
    /// nothing while containment is off.
    pub fn sweep(wait: Duration) -> Swept {
        if !is_on() {
            return Swept::default();
        }
        let _one = SWEEPS.lock().unwrap_or_else(PoisonError::into_inner);
        let me = std::process::id();
        passes(Instant::now() + wait, |until| {
            // Listed and signalled under the lock: a companion being
            // started is registered first, or not yet started.
            let (killed, unknown) = {
                let mut l = leaders();
                l.by_pid.retain(|pid, start| keep(seen(*pid), *start));
                let listing = children(me);
                let mut unknown = listing.unknown;
                let mut killed = Vec::new();
                for (pid, _) in listing.pids {
                    if l.by_pid.contains_key(&pid) {
                        continue;
                    }
                    match kill_child(me, pid) {
                        Ok(Some(k)) => killed.push(k),
                        Ok(None) => {}
                        Err(()) => unknown += 1,
                    }
                }
                (killed, unknown)
            };
            let reaped = killed.iter().filter(|k| reap(k, until)).count();
            Pass {
                found: killed.len() + unknown,
                reaped,
            }
        })
    }

    /// Reaps every stray that has exited (a zombie that isn't a registered
    /// companion), killing nothing: a running one is left to the next
    /// sweep. Skipped while a sweep runs, which reaps them itself. Does
    /// nothing while containment is off.
    pub fn reap_exited() -> usize {
        if !is_on() {
            return 0;
        }
        let Ok(_one) = SWEEPS.try_lock() else {
            return 0;
        };
        let me = std::process::id();
        let exited: Vec<u32> = {
            let l = leaders();
            children(me)
                .pids
                .into_iter()
                .filter(|(pid, zombie)| *zombie && !l.by_pid.contains_key(pid))
                .map(|(pid, _)| pid)
                .collect()
        };
        exited
            .into_iter()
            .filter_map(|pid| i32::try_from(pid).ok().and_then(Pid::from_raw))
            .filter(|p| matches!(waitpid(Some(*p), WaitOptions::NOHANG), Ok(Some(_))))
            .count()
    }

    /// For the init: kills every child of this process that hasn't exited,
    /// and waits for each to exit (it isn't reaped here: the init reaps).
    /// Passes repeat, so what a killed child leaves on exiting is taken
    /// too, until one finds none or `wait` has passed.
    pub(crate) fn kill_all_children(wait: Duration) -> Swept {
        let me = std::process::id();
        passes(Instant::now() + wait, |until| {
            let listing = children(me);
            let mut unknown = listing.unknown;
            let mut killed = Vec::new();
            for (pid, zombie) in listing.pids {
                if zombie || super::super::pidfile::forbidden_pid(pid) {
                    continue;
                }
                match kill_child(me, pid) {
                    Ok(Some(_)) => killed.push(pid),
                    Ok(None) => {}
                    Err(()) => unknown += 1,
                }
            }
            let exited = killed.iter().filter(|p| exited(**p, until)).count();
            Pass {
                found: killed.len() + unknown,
                reaped: exited,
            }
        })
    }

    /// Waits, polling until `until`, for `pid` to be gone or a zombie.
    fn exited(pid: u32, until: Instant) -> bool {
        loop {
            match seen(pid) {
                Seen::Gone | Seen::Is { zombie: true, .. } => return true,
                _ if Instant::now() >= until => return false,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// One pass of a sweep: strays found (signalled, or that couldn't be
    /// read) and how many of them were dealt with.
    #[derive(Debug, Clone, Copy)]
    struct Pass {
        found: usize,
        reaped: usize,
    }

    /// Runs passes until one finds no stray (complete) or `until` passes
    /// (strays left: at least one, the last pass's unreaped or, when all
    /// were reaped but more keep coming, one).
    fn passes(until: Instant, mut pass: impl FnMut(Instant) -> Pass) -> Swept {
        let mut done = Swept::default();
        loop {
            let p = pass(until);
            done.reaped += p.reaped;
            if p.found == 0 {
                return done;
            }
            if Instant::now() >= until {
                done.left = p.found.saturating_sub(p.reaped).max(1);
                return done;
            }
        }
    }

    /// A child signalled for the sweep: its pid, and its pidfd where the
    /// kernel has them.
    struct Killed {
        pid: Pid,
        fd: Option<OwnedFd>,
    }

    /// SIGKILL to `pid` if it is `parent`'s child and `parent` is this
    /// process, checked after its pidfd is open (the pidfd pins the
    /// process). `false` if it isn't, is gone, or couldn't be checked.
    #[cfg(test)]
    fn kill_child_of(parent: u32, pid: u32) -> bool {
        matches!(kill_child(parent, pid), Ok(Some(_)))
    }

    /// `Ok(None)`: not this process's child, or gone. `Err`: it couldn't
    /// be checked.
    fn kill_child(parent: u32, pid: u32) -> Result<Option<Killed>, ()> {
        // Only this process's own children, never itself or pid 1.
        let me = std::process::id();
        if parent != me || pid <= 1 || pid == me {
            return Ok(None);
        }
        let Some(p) = i32::try_from(pid).ok().and_then(Pid::from_raw) else {
            return Ok(None);
        };
        let ours = || match seen(pid) {
            Seen::Is { ppid, .. } => Ok(ppid == parent),
            Seen::Gone => Ok(false),
            Seen::Unknown => Err(()),
        };
        match pidfd_open(p, PidfdFlags::empty()) {
            Ok(fd) => {
                if !ours()? {
                    return Ok(None);
                }
                // A zombie can't be signalled; it's reaped all the same.
                let _ = pidfd_send_signal(&fd, Signal::KILL);
                Ok(Some(Killed {
                    pid: p,
                    fd: Some(fd),
                }))
            }
            Err(Errno::SRCH) => Ok(None),
            // An unreaped child of ours keeps its pid, so without pidfds
            // the pid is as good, for our own children only.
            Err(Errno::NOSYS) => {
                if !ours()? {
                    return Ok(None);
                }
                let _ = rustix::process::kill_process(p, Signal::KILL);
                Ok(Some(Killed { pid: p, fd: None }))
            }
            Err(_) => Err(()),
        }
    }

    /// Reaps a killed child by its own pidfd, or by its own pid where the
    /// kernel can't wait on a pidfd, polling until `until`. Whether it was
    /// reaped (or already had been).
    fn reap(k: &Killed, until: Instant) -> bool {
        let by_pid = || waitpid(Some(k.pid), WaitOptions::NOHANG).map(|s| s.is_some());
        loop {
            let r = match &k.fd {
                Some(fd) => match waitid(
                    WaitId::PidFd(fd.as_fd()),
                    WaitIdOptions::EXITED | WaitIdOptions::NOHANG,
                ) {
                    Err(Errno::INVAL) => by_pid(),
                    other => other.map(|s| s.is_some()),
                },
                None => by_pid(),
            };
            match r {
                Ok(true) | Err(Errno::CHILD) => return true,
                _ if Instant::now() >= until => return false,
                _ => std::thread::sleep(Duration::from_millis(5)),
            }
        }
    }

    /// What `/proc/<pid>/stat` says about a process.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum Seen {
        /// No such process.
        Gone,
        /// It couldn't be read.
        Unknown,
        Is {
            ppid: u32,
            start: u64,
            zombie: bool,
        },
    }

    fn seen(pid: u32) -> Seen {
        match fs::read_to_string(format!("/proc/{pid}/stat")) {
            Ok(stat) => parse_stat(&stat).unwrap_or(Seen::Unknown),
            Err(e) => seen_error(&e),
        }
    }

    /// A failed read: gone when there's no such process; another user's
    /// process (`hidepid`), which is never this process's child, reads as
    /// gone too; anything else is unknown.
    fn seen_error(e: &io::Error) -> Seen {
        let srch = e.raw_os_error() == Some(Errno::SRCH.raw_os_error());
        match e.kind() {
            io::ErrorKind::NotFound | io::ErrorKind::PermissionDenied => Seen::Gone,
            _ if srch => Seen::Gone,
            _ => Seen::Unknown,
        }
    }

    /// The state, parent and start time, counted after the command name's
    /// last `)` (fields 3, 4 and 22 as `proc(5)` numbers them).
    fn parse_stat(stat: &str) -> Option<Seen> {
        let rest = &stat[stat.rfind(')')? + 1..];
        let f: Vec<&str> = rest.split_whitespace().collect();
        Some(Seen::Is {
            zombie: *f.first()? == "Z",
            ppid: f.get(1)?.parse().ok()?,
            start: f.get(19)?.parse().ok()?,
        })
    }

    /// This process's children (pid, whether a zombie), and how many
    /// processes couldn't be read (the whole list counts as one when
    /// `/proc` can't be listed).
    struct Listing {
        pids: Vec<(u32, bool)>,
        unknown: usize,
    }

    fn children(parent: u32) -> Listing {
        let mut out = Listing {
            pids: Vec::new(),
            unknown: 0,
        };
        let Ok(dir) = fs::read_dir("/proc") else {
            out.unknown = 1;
            return out;
        };
        for entry in dir {
            let Ok(entry) = entry else {
                out.unknown += 1;
                continue;
            };
            let Some(pid) = entry.file_name().to_str().and_then(|n| n.parse().ok()) else {
                continue;
            };
            match seen(pid) {
                Seen::Is { ppid, zombie, .. } if ppid == parent => out.pids.push((pid, zombie)),
                Seen::Unknown => out.unknown += 1,
                _ => {}
            }
        }
        out
    }

    /// The pids whose parent is `parent`.
    #[cfg(test)]
    fn children_of(parent: u32) -> Vec<u32> {
        children(parent).pids.into_iter().map(|(p, _)| p).collect()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn sleeper() -> std::process::Child {
            std::process::Command::new("sleep")
                .arg("30")
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"))
        }

        fn start_of(pid: u32) -> u64 {
            match seen(pid) {
                Seen::Is { start, .. } => start,
                other => panic!("{other:?}"),
            }
        }

        #[test]
        fn an_entry_ends_only_when_its_pid_is_seen_gone_or_reused() {
            assert!(keep(Seen::Unknown, 7), "a failed read keeps it");
            assert!(!keep(Seen::Gone, 7));
            let is = |start| Seen::Is {
                ppid: 1,
                start,
                zombie: false,
            };
            assert!(keep(is(7), 7));
            assert!(!keep(is(8), 7), "another process on the pid");
        }

        #[test]
        fn a_failed_read_is_unknown_unless_the_process_is_gone() {
            let err = |e: Errno| io::Error::from(e);
            assert_eq!(seen_error(&err(Errno::NOENT)), Seen::Gone);
            assert_eq!(seen_error(&err(Errno::SRCH)), Seen::Gone);
            assert_eq!(seen_error(&err(Errno::ACCESS)), Seen::Gone);
            for e in [Errno::MFILE, Errno::NFILE, Errno::NOMEM, Errno::IO] {
                assert_eq!(seen_error(&err(e)), Seen::Unknown, "{e:?}");
            }
            assert_eq!(parse_stat("1 (x) R"), None);
            assert_eq!(
                parse_stat(&format!("9 (a) b) Z 4{}", " 0".repeat(17) + " 55")),
                Some(Seen::Is {
                    ppid: 4,
                    start: 55,
                    zombie: true
                })
            );
        }

        #[test]
        fn a_stale_entry_never_shields_a_pid() {
            let mut child = sleeper();
            let pid = child.id();
            let start = start_of(pid);
            leaders().by_pid.insert(pid, start + 1);
            leaders().by_pid.retain(|p, s| keep(seen(*p), *s));
            assert!(!leaders().by_pid.contains_key(&pid));
            leaders().by_pid.insert(pid, start);
            let leader = Leader(Some((pid, start)));
            assert!(!leader.gone());
            leader.reaped();
            assert!(!leaders().by_pid.contains_key(&pid));
            let _ = child.kill();
            let _ = child.wait();
        }

        #[test]
        fn only_a_direct_child_is_killed() {
            // `sh` waits on its own `sleep`: the sleep is a grandchild.
            let mut sh = std::process::Command::new("sh")
                .args(["-c", "sleep 30 & wait"])
                .spawn()
                .unwrap_or_else(|e| panic!("{e}"));
            let me = std::process::id();
            let until = Instant::now() + Duration::from_secs(10);
            let grandchild = loop {
                if let Some(p) = children_of(sh.id()).first() {
                    break *p;
                }
                assert!(Instant::now() < until, "no grandchild");
                std::thread::sleep(Duration::from_millis(10));
            };
            assert!(!kill_child_of(me, grandchild), "a grandchild was killed");
            assert!(matches!(seen(grandchild), Seen::Is { zombie: false, .. }));
            // Another parent named: nothing.
            assert!(!kill_child_of(sh.id(), grandchild));
            // The direct child is.
            assert!(kill_child_of(me, sh.id()));
            let status = sh.wait().unwrap_or_else(|e| panic!("{e}"));
            assert!(!status.success());
            // Never this process or pid 1.
            assert!(!kill_child_of(me, me));
            assert!(!kill_child_of(me, 1));
            if let Some(p) = Pid::from_raw(grandchild as i32) {
                let _ = rustix::process::kill_process(p, Signal::KILL);
            }
        }

        #[test]
        fn a_sweep_that_runs_out_of_time_reports_strays_left() {
            let until = Instant::now() + Duration::from_millis(50);
            // Strays keep coming and none is reaped in time.
            let s = passes(until, |_| Pass {
                found: 2,
                reaped: 0,
            });
            assert_eq!(s.left, 2);
            assert!(!s.complete());
            // Every one reaped, but more keep coming.
            let s = passes(until, |_| Pass {
                found: 1,
                reaped: 1,
            });
            assert!(s.left >= 1 && s.reaped >= 1);
        }

        #[test]
        fn a_sweep_that_finds_none_is_complete() {
            let mut n = 0;
            let s = passes(Instant::now() + Duration::from_secs(10), |_| {
                n += 1;
                Pass {
                    found: usize::from(n < 3),
                    reaped: usize::from(n < 3),
                }
            });
            assert_eq!(s, Swept { reaped: 2, left: 0 });
            assert!(s.complete());
        }

        #[test]
        fn children_are_found_by_their_parent() {
            let mut child = sleeper();
            assert!(children_of(std::process::id()).contains(&child.id()));
            let _ = child.kill();
            let _ = child.wait();
        }
    }
}
