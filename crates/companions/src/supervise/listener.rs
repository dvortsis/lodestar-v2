//! Who listens on a managed companion's loopback port (X-cmp09-fix).
//!
//! Before a run is marked ready ([`super::bind::Bindings::try_ready`]),
//! every listening socket that accepts connections to `127.0.0.1` on the
//! port must belong to the process the supervisor started for that run:
//! - **Linux:** the socket's inode, from `/proc/net/tcp` and `tcp6`, must
//!   be among the open sockets of the child or a process descended from it
//!   (Lodestar's launcher `exec`s, so the child's pid is the companion's).
//! - **Windows:** each listener's owning process, from
//!   `Get-NetTCPConnection`, must be the child itself. The companion is
//!   spawned directly there (the launcher is Linux-only), and it listens
//!   in its own process.
//! - **Anywhere else:** it can't be told, so it's never ready. No native
//!   companion is offered there.
//!
//! What can't be read or parsed is [`Owner::Unknown`], which never counts:
//! it fails closed.

/// The answer for one port and one process.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Owner {
    /// Every listener that accepts `127.0.0.1` on the port is the
    /// process's (or, on Linux, a descendant's).
    Ours,
    /// At least one such listener belongs to another process.
    Other,
    /// Nothing listens there.
    Nobody,
    /// It couldn't be told.
    Unknown,
}

impl Owner {
    /// The code a refusal records ([`super::bind::Bindings::refusal`]).
    pub fn code(self) -> &'static str {
        match self {
            Owner::Ours => "listener_ours",
            Owner::Other => "listener_not_ours",
            Owner::Nobody => "listener_missing",
            Owner::Unknown => "listener_unverified",
        }
    }
}

/// Who listens on `127.0.0.1:port`, compared with process `pid`. It
/// blocks (it reads `/proc`, or runs PowerShell): call it from a blocking
/// thread.
pub fn owner(port: u16, pid: u32) -> Owner {
    imp::owner(port, pid)
}

/// Every listening socket on `port` in a `/proc/net/tcp` (or, with `v6`,
/// `tcp6`) table: the address it's bound to, its uid and its inode. `None`
/// when a row can't be read ([`crate::loopback`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn bound_in_table(
    table: &str,
    v6: bool,
    port: u16,
) -> Option<Vec<(std::net::IpAddr, u32, u64)>> {
    linux::bound(table, v6, port)
}

/// The sockets in a `/proc/net/tcp` (or, with `v6`, `tcp6`) table on the
/// server side of the connection from `client` to `server`: rows whose
/// local address is `server` and remote address `client`, in a state a
/// live connection has (established, half-open or half-closed by the
/// client), as `(uid, inode)`; IPv4-mapped addresses count as the IPv4
/// address. A socket no process has accepted yet has inode 0, and its uid
/// column doesn't name an owner. `None` when a row can't be read
/// ([`crate::loopback::peer`]).
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn connection_in_table(
    table: &str,
    v6: bool,
    server: std::net::SocketAddr,
    client: std::net::SocketAddr,
) -> Option<Vec<(u32, u64)>> {
    linux::connection(table, v6, server, client)
}

/// Whether that table has the connection's server side in any other state:
/// one its server has closed, or half of it, but could still read from.
/// `None` when a row can't be read.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn closing_in_table(
    table: &str,
    v6: bool,
    server: std::net::SocketAddr,
    client: std::net::SocketAddr,
) -> Option<bool> {
    linux::closing(table, v6, server, client)
}

/// How a socket's holder stands to this process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default)]
pub enum Kin {
    /// This process, or one that doesn't descend from it. On platforms
    /// where it isn't read, every holder.
    #[default]
    Apart,
    /// A process descended from this one: a companion Lodestar runs, or
    /// something it started. By the process id of the direct child it
    /// descends from, or this process's own id when several share it.
    Child(u32),
    /// It couldn't be told.
    Unknown,
}

/// Who holds each of the sockets `inodes`, by the processes under `proc`,
/// as process `me` sees them.
///
/// A socket is a companion's when any descendant of `me` has it open. It's
/// taken as apart only when `me` or a process found not to descend from it
/// has it open, or when `me` has no descendants at all: one that no process
/// is found with is unknown. A process whose parents can't be followed is
/// neither. It's read a few times before that's the answer, as processes
/// come and go. Once `late` says the time is up, every one is unknown. It
/// blocks.
#[cfg(target_os = "linux")]
pub(crate) fn kin(
    proc: &std::path::Path,
    me: u32,
    inodes: &[u64],
    late: Late<'_>,
) -> std::collections::HashMap<u64, Kin> {
    imp::kin(proc, me, inodes, late)
}

/// [`kin`] for a program that runs beside the server, not in it (a
/// `lodestar` command), so no companion descends from it.
///
/// `companions` is the folder companions run from. The answer for each
/// socket is a companion's, apart from them, or unknown when it can't be
/// told. It blocks.
#[cfg(target_os = "linux")]
pub(crate) fn kin_beside(
    proc: &std::path::Path,
    me: u32,
    uid: u32,
    companions: &std::path::Path,
    inodes: &[u64],
    late: Late<'_>,
) -> std::collections::HashMap<u64, Kin> {
    imp::kin_beside(proc, me, uid, companions, inodes, late)
}

/// How long one look through `/proc` may take. How many processes,
/// descriptors and sockets there are to read is up to the programs on this
/// computer, so past it the look ends and nothing is told.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) const LOOK: std::time::Duration = std::time::Duration::from_secs(2);

/// Whether a look's time is up. Once it is, it stays so.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) type Late<'a> = &'a dyn Fn() -> bool;

/// [`LOOK`] from now.
#[cfg(target_os = "linux")]
pub(crate) fn limit() -> impl Fn() -> bool {
    let from = std::time::Instant::now();
    move || from.elapsed() >= LOOK
}

/// `/proc`'s `net/tcp`, then `tcp6` (with `true`), which a kernel without
/// IPv6 doesn't have. `None` when one can't be read, or not in time.
#[cfg(target_os = "linux")]
pub(crate) fn tables(proc: &std::path::Path, late: Late<'_>) -> Option<Vec<(String, bool)>> {
    imp::tables(proc, late)
}

#[cfg(target_os = "linux")]
mod imp {
    use std::collections::{HashMap, HashSet};
    use std::fs;
    use std::io::{self, ErrorKind, Read as _};
    use std::path::Path;

    use super::linux::{Line, Process};
    use super::{Kin, Late, Owner};

    pub(super) fn owner(port: u16, pid: u32) -> Owner {
        owner_in(Path::new("/proc"), port, pid, &super::limit())
    }

    /// See [`super::tables`].
    pub(super) fn tables(proc: &Path, late: Late<'_>) -> Option<Vec<(String, bool)>> {
        let mut out = Vec::new();
        for (file, v6) in [("net/tcp", false), ("net/tcp6", true)] {
            match read(&proc.join(file), late) {
                Ok(text) => out.push((text, v6)),
                // A kernel without IPv6 has no tcp6.
                Err(e) if v6 && e.kind() == ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        Some(out)
    }

    /// A file's text, read a piece at a time while there's time.
    fn read(path: &Path, late: Late<'_>) -> io::Result<String> {
        let mut file = fs::File::open(path)?;
        let mut text = Vec::new();
        while !late() {
            if (&mut file).take(1 << 16).read_to_end(&mut text)? == 0 {
                return String::from_utf8(text).map_err(|_| ErrorKind::InvalidData.into());
            }
        }
        Err(ErrorKind::TimedOut.into())
    }

    /// The same against another `/proc` (tests).
    pub(super) fn owner_in(proc: &Path, port: u16, pid: u32, late: Late<'_>) -> Owner {
        let mut inodes = Vec::new();
        let Some(tables) = tables(proc, late) else {
            return Owner::Unknown;
        };
        for (text, v6) in tables {
            match super::linux::listeners(&text, v6, port) {
                Some(found) => inodes.extend(found),
                None => return Owner::Unknown,
            }
        }
        if inodes.is_empty() {
            return Owner::Nobody;
        }
        let Some(ours) = group_sockets(proc, pid, late) else {
            return Owner::Unknown;
        };
        if inodes.iter().all(|i| ours.contains(i)) {
            Owner::Ours
        } else {
            Owner::Other
        }
    }

    /// The socket inodes open in `pid` and every process descended from
    /// it (by parent, not by process group, which another process of the
    /// same session could join). `None` when the child's own descriptors
    /// can't be read, or a descendant's can't be for any reason but its
    /// having exited, or the time is up.
    fn group_sockets(proc: &Path, pid: u32, late: Late<'_>) -> Option<HashSet<u64>> {
        let mut parents = HashMap::new();
        for entry in fs::read_dir(proc).ok()?.flatten() {
            if late() {
                return None;
            }
            let Some(n) = entry
                .file_name()
                .to_str()
                .and_then(|n| n.parse::<u32>().ok())
            else {
                continue;
            };
            if n == pid {
                continue;
            }
            // One that exited meanwhile has no stat: it's not counted.
            let Ok(stat) = fs::read_to_string(entry.path().join("stat")) else {
                continue;
            };
            if let Some(parent) = super::linux::parent(&stat) {
                parents.insert(n, parent);
            }
        }
        let mut members = vec![pid];
        members.extend(
            parents
                .keys()
                .copied()
                .filter(|&n| super::linux::descends(&parents, n, pid)),
        );
        let mut all = HashSet::new();
        for m in members {
            match sockets(proc, m, late) {
                Ok(found) => all.extend(found),
                Err(e) if m != pid && e.kind() == ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
        Some(all)
    }

    /// The socket inodes open in `pid`: an error once the time is up.
    fn sockets(proc: &Path, pid: u32, late: Late<'_>) -> io::Result<HashSet<u64>> {
        let mut found = HashSet::new();
        for fd in fs::read_dir(proc.join(pid.to_string()).join("fd"))?.flatten() {
            if late() {
                return Err(ErrorKind::TimedOut.into());
            }
            // A descriptor closed meanwhile has no link.
            let link = fs::read_link(fd.path()).ok();
            found.extend(link.and_then(|l| super::linux::socket_inode(&l.to_string_lossy())));
        }
        Ok(found)
    }

    /// How often the processes are read before a socket's holder is given
    /// up on, and how long after each reading.
    const TRIES: u32 = 4;
    const AGAIN: std::time::Duration = std::time::Duration::from_millis(5);

    /// See [`super::kin`].
    pub(super) fn kin(proc: &Path, me: u32, inodes: &[u64], late: Late<'_>) -> HashMap<u64, Kin> {
        let mut told = HashMap::new();
        for n in 0..TRIES {
            if n > 0 {
                std::thread::sleep(AGAIN);
            }
            read_kin(proc, me, inodes, &mut told, late);
            if late() || inodes.iter().all(|i| told.contains_key(i)) {
                break;
            }
        }
        // A look cut short can have missed a companion that holds one too.
        if late() {
            told.clear();
        }
        for i in inodes {
            told.entry(*i).or_insert(Kin::Unknown);
        }
        told
    }

    /// One reading of [`super::kin`]: what it can tell goes into `told`.
    fn read_kin(
        proc: &Path,
        me: u32,
        inodes: &[u64],
        told: &mut HashMap<u64, Kin>,
        late: Late<'_>,
    ) {
        // Its own sockets first: a child it's just starting has them all
        // until it runs its own program.
        if let Ok(own) = sockets(proc, me, late) {
            for i in inodes.iter().filter(|i| own.contains(i)) {
                told.insert(*i, Kin::Apart);
            }
        }
        let missing = |told: &HashMap<u64, Kin>| -> Vec<u64> {
            (inodes.iter().copied())
                .filter(|i| !told.contains_key(i))
                .collect()
        };
        let left = missing(told);
        if left.is_empty() {
            return;
        }
        let Some(mut all) = family(proc, me, late) else {
            return;
        };
        if all.childless() {
            // Read again: one can start behind a reading as its parent ends
            // ahead of it.
            match family(proc, me, late) {
                Some(again) => all = again,
                None => return,
            }
        }
        if all.childless() {
            // Nothing of Lodestar's runs: no socket is a companion's.
            told.extend(left.into_iter().map(|i| (i, Kin::Apart)));
            return;
        }
        for (pid, top) in all.children {
            let Ok(open) = sockets(proc, pid, late) else {
                if late() {
                    return;
                }
                continue;
            };
            for i in left.iter().filter(|i| open.contains(i)) {
                // One that two companions hold is neither's own.
                told.entry(*i)
                    .and_modify(|k| {
                        if *k != Kin::Child(top) {
                            *k = Kin::Child(me);
                        }
                    })
                    .or_insert(Kin::Child(top));
            }
        }
        for pid in all.apart {
            let left = missing(told);
            if left.is_empty() {
                return;
            }
            let Ok(open) = sockets(proc, pid, late) else {
                if late() {
                    return;
                }
                continue;
            };
            let found: Vec<u64> = left.into_iter().filter(|i| open.contains(i)).collect();
            // Its parents again, now that it's known to hold the socket.
            if !found.is_empty()
                && super::linux::line(me, pid, |p| process(proc, p)) == Some(Line::Apart)
            {
                told.extend(found.into_iter().map(|i| (i, Kin::Apart)));
            }
        }
    }

    /// See [`super::kin_beside`].
    pub(super) fn kin_beside(
        proc: &Path,
        me: u32,
        uid: u32,
        companions: &Path,
        inodes: &[u64],
        late: Late<'_>,
    ) -> HashMap<u64, Kin> {
        // Where it really is, as a process's program shows it.
        let folder = fs::canonicalize(companions).unwrap_or_else(|_| companions.to_owned());
        let mut told: HashMap<u64, Kin> = HashMap::new();
        for n in 0..TRIES {
            if n > 0 {
                std::thread::sleep(AGAIN);
            }
            // Read whole each time: one reading can miss a second holder.
            told.clear();
            for pid in fs::read_dir(proc).into_iter().flatten().flatten() {
                if late() {
                    break;
                }
                let name = pid.file_name();
                let Some(pid) = name.to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                let Ok(open) = sockets(proc, pid, late) else {
                    continue;
                };
                let held: Vec<u64> = (inodes.iter().copied())
                    .filter(|i| open.contains(i))
                    .collect();
                if held.is_empty() {
                    continue;
                }
                let kin = match pid == me {
                    true => Kin::Apart,
                    false => beside(proc, me, uid, &folder, pid),
                };
                for i in held {
                    let k = told.entry(i).or_insert(kin);
                    *k = match (*k, kin) {
                        (c @ Kin::Child(_), _) | (_, c @ Kin::Child(_)) => c,
                        (Kin::Apart, Kin::Apart) => Kin::Apart,
                        _ => Kin::Unknown,
                    };
                }
            }
            if late() || inodes.iter().all(|i| told.contains_key(i)) {
                break;
            }
        }
        if late() {
            told.clear();
        }
        for i in inodes {
            told.entry(*i).or_insert(Kin::Unknown);
        }
        told
    }

    /// How `pid` stands to a Lodestar that isn't this process.
    fn beside(proc: &Path, me: u32, uid: u32, folder: &Path, pid: u32) -> Kin {
        let mut at = pid;
        let mut child: Option<Process> = None;
        for _ in 0..256 {
            let Some(this) = process(proc, at) else {
                return Kin::Unknown;
            };
            if child.is_some_and(|c| this.started > c.started) {
                return Kin::Unknown;
            }
            // This command itself starts no companion.
            if at != me {
                match companion(proc, uid, folder, at) {
                    Some(true) => return Kin::Child(at),
                    Some(false) => {}
                    None => return Kin::Unknown,
                }
            }
            if this.parent == 0 {
                return Kin::Apart;
            }
            (at, child) = (this.parent, Some(this));
        }
        Kin::Unknown
    }

    /// Whether `pid` is Lodestar or a companion's program. `None` when it
    /// can't be told.
    fn companion(proc: &Path, uid: u32, folder: &Path, pid: u32) -> Option<bool> {
        let dir = proc.join(pid.to_string());
        match fs::read_link(dir.join("exe")) {
            Ok(exe) => {
                let name = exe.file_name()?.to_string_lossy().into_owned();
                let name = name.strip_suffix(" (deleted)").unwrap_or(&name);
                Some(name == "lodestar" || exe.starts_with(folder))
            }
            Err(_) => {
                let status = fs::read_to_string(dir.join("status")).ok()?;
                let uids = super::linux::uids(&status)?;
                (!uids.contains(&uid)).then_some(false)
            }
        }
    }

    /// Every process but `me`, by where its parents lead.
    #[derive(Default)]
    struct Family {
        /// Its descendants, each with the direct child it comes from.
        children: Vec<(u32, u32)>,
        apart: Vec<u32>,
        /// Whether one's parents couldn't be followed.
        unsure: bool,
    }

    impl Family {
        fn childless(&self) -> bool {
            self.children.is_empty() && !self.unsure
        }
    }

    fn family(proc: &Path, me: u32, late: Late<'_>) -> Option<Family> {
        let all = processes(proc, late)?;
        // One that doesn't show `me` shows other processes than its own.
        all.get(&me)?;
        let mut out = Family::default();
        for pid in all.keys().copied().filter(|p| *p != me) {
            match super::linux::line(me, pid, |p| all.get(&p).copied()) {
                Some(Line::Child(top)) => out.children.push((pid, top)),
                Some(Line::Apart) => out.apart.push(pid),
                None => out.unsure = true,
            }
        }
        Some(out)
    }

    /// Every process: its parent and when it started. `None` once the time
    /// is up.
    fn processes(proc: &Path, late: Late<'_>) -> Option<HashMap<u32, Process>> {
        let mut all = HashMap::new();
        for e in fs::read_dir(proc).ok()?.flatten() {
            if late() {
                return None;
            }
            let pid = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok());
            all.extend(pid.and_then(|p| Some((p, process(proc, p)?))));
        }
        Some(all)
    }

    fn process(proc: &Path, pid: u32) -> Option<Process> {
        let stat = fs::read_to_string(proc.join(pid.to_string()).join("stat")).ok()?;
        super::linux::process(&stat)
    }

    #[cfg(test)]
    mod tests {
        use std::cell::Cell;

        use super::*;

        /// A `/proc` of made-up processes.
        struct Fake(tempfile::TempDir);

        impl Fake {
            fn new() -> Fake {
                Fake(tempfile::tempdir().unwrap())
            }

            /// `pid`, a child of `parent`, holding the sockets `open`.
            fn with(self, pid: u32, parent: u32, open: &[u64]) -> Fake {
                self.at(pid, parent, u64::from(pid), open)
            }

            fn at(self, pid: u32, parent: u32, started: u64, open: &[u64]) -> Fake {
                Fake::put(self.0.path(), pid, parent, started, open);
                self
            }

            /// The program `pid` runs.
            fn runs(self, pid: u32, exe: &str) -> Fake {
                let link = self.0.path().join(pid.to_string()).join("exe");
                std::os::unix::fs::symlink(exe, link).unwrap();
                self
            }

            /// `pid` under `uid`, its program unreadable.
            fn hidden(self, pid: u32, uid: u32) -> Fake {
                let status = format!("Name:\ta\nUid:\t{uid}\t{uid}\t{uid}\t{uid}\nGid:\t0\n");
                fs::write(self.0.path().join(pid.to_string()).join("status"), status).unwrap();
                self
            }

            fn put(proc: &Path, pid: u32, parent: u32, started: u64, open: &[u64]) {
                let dir = proc.join(pid.to_string());
                fs::create_dir_all(dir.join("fd")).unwrap();
                let zeros = "0 ".repeat(17);
                let stat = format!("{pid} (a) b) S {parent} {zeros}{started} 0 0\n");
                fs::write(dir.join("stat"), stat).unwrap();
                for (n, i) in open.iter().enumerate() {
                    let link = dir.join("fd").join(n.to_string());
                    std::os::unix::fs::symlink(format!("socket:[{i}]"), link).unwrap();
                }
            }

            /// `pid`'s descriptors can't be read.
            fn closed(self, pid: u32) -> Fake {
                let fd = self.0.path().join(pid.to_string()).join("fd");
                fs::remove_dir_all(&fd).unwrap();
                fs::write(&fd, "").unwrap();
                self
            }

            /// Socket 7's holder, as process 10 sees it.
            fn kin(&self) -> Kin {
                self.kin_with(&|| false)
            }

            fn kin_with(&self, late: Late<'_>) -> Kin {
                kin(self.0.path(), 10, &[7], late)[&7]
            }
        }

        /// How often a whole look asks for the time, and, with it up from
        /// the `n`th time on, what the look says.
        fn asked(p: &Fake) -> u32 {
            let n = Cell::new(0);
            p.kin_with(&|| {
                n.set(n.get() + 1);
                false
            });
            n.get()
        }

        fn up_at(p: &Fake, n: u32) -> (Kin, u32) {
            let asked = Cell::new(0);
            let kin = p.kin_with(&|| {
                asked.set(asked.get() + 1);
                asked.get() >= n
            });
            (kin, asked.get())
        }

        #[test]
        fn beside_the_server_a_companions_program_isnt_your_own() {
            const ME: u32 = 900;
            const UID: u32 = 1000;
            let folder = Path::new("/data/companions");
            let never = || false;
            let kin_of = |f: &Fake| kin_beside(f.0.path(), ME, UID, folder, &[7], &never)[&7];
            let base = || {
                Fake::new()
                    .with(1, 0, &[])
                    .hidden(1, 0)
                    .with(20, 1, &[])
                    .runs(20, "/usr/bin/bash")
                    .with(ME, 20, &[])
                    .runs(ME, "/usr/bin/lodestar")
            };
            // The user's own proxy.
            for parent in [1, 20] {
                let f = base().with(30, parent, &[7]).runs(30, "/usr/bin/proxy");
                assert_eq!(kin_of(&f), Kin::Apart, "{parent}");
            }
            // One this command holds itself.
            assert_eq!(
                kin_of(&base().with(901, ME, &[7]).runs(901, "/bin/a")),
                Kin::Apart
            );
            // A companion.
            let exe = "/data/companions/prowlarr/Prowlarr";
            let f = base().with(30, 1, &[7]).runs(30, exe);
            assert_eq!(kin_of(&f), Kin::Child(30));
            let f = base().with(29, 1, &[]).runs(29, exe).with(30, 29, &[7]);
            assert_eq!(kin_of(&f.runs(30, "/bin/sh")), Kin::Child(29));
            for server in ["/usr/bin/lodestar", "/usr/bin/lodestar (deleted)"] {
                let f = base().with(28, 1, &[]).runs(28, server).with(30, 28, &[7]);
                assert_eq!(kin_of(&f.runs(30, "/bin/sh")), Kin::Child(28), "{server}");
            }
            let f = Fake::new().with(1, 0, &[]).runs(1, "/usr/bin/lodestar");
            let f = f.with(ME, 0, &[]).with(30, 1, &[7]).runs(30, "/bin/sh");
            assert_eq!(kin_of(&f), Kin::Child(1));
            let f = base().with(30, 1, &[7]).runs(30, exe);
            let f = f.with(31, 20, &[7]).runs(31, "/usr/bin/proxy");
            assert_eq!(kin_of(&f), Kin::Child(30));
        }

        #[test]
        fn beside_the_server_what_cant_be_read_is_unknown() {
            const ME: u32 = 900;
            const UID: u32 = 1000;
            let folder = Path::new("/data/companions");
            let kin_by =
                |f: &Fake, late: Late<'_>| kin_beside(f.0.path(), ME, UID, folder, &[7], late)[&7];
            let kin_of = |f: &Fake| kin_by(f, &|| false);
            let base = || Fake::new().with(1, 0, &[]).hidden(1, 0).with(ME, 1, &[]);
            let proxy = |f: Fake, parent| f.with(30, parent, &[7]).runs(30, "/usr/bin/proxy");
            assert_eq!(kin_of(&proxy(base(), 1)), Kin::Apart);
            assert_eq!(kin_of(&base()), Kin::Unknown);
            let f = base().with(30, 1, &[7]);
            assert_eq!(kin_of(&f.hidden(30, UID)), Kin::Unknown);
            let f = base().with(29, 1, &[]).hidden(29, UID);
            assert_eq!(kin_of(&proxy(f, 29)), Kin::Unknown);
            let f = base().with(29, 1, &[]);
            assert_eq!(kin_of(&proxy(f, 29)), Kin::Unknown);
            assert_eq!(kin_of(&proxy(base(), 29)), Kin::Unknown);
            let f = base().at(29, 1, 99, &[]).runs(29, "/bin/sh");
            assert_eq!(kin_of(&proxy(f, 29)), Kin::Unknown);
            let f = base().with(29, 1, &[]).hidden(29, 33);
            assert_eq!(kin_of(&proxy(f, 29)), Kin::Apart);
            // Out of time.
            assert_eq!(kin_by(&proxy(base(), 1), &|| true), Kin::Unknown);
        }

        #[test]
        fn a_look_ends_when_its_time_is_up_and_tells_nothing() {
            let many: Vec<u64> = (100..400).collect();
            let app = Fake::new()
                .with(1, 0, &[])
                .with(10, 1, &[3])
                .with(20, 10, &many)
                .with(30, 1, &[7]);
            let app = (40..60).fold(app, |p, n| p.with(n, 10, &[n.into()]));
            let whole = asked(&app);
            assert!(whole > 300, "each descriptor is a step: {whole}");
            assert_eq!(up_at(&app, whole + 1).0, Kin::Apart);
            // Wherever it's cut, it stops within a few steps, untold.
            for n in 1..=whole {
                let (kin, asked) = up_at(&app, n);
                assert_eq!(kin, Kin::Unknown, "{n}");
                assert!(asked <= n + 8, "{n}: {asked}");
            }
            // A companion's, cut before the other one that holds it.
            let two = Fake::new()
                .with(1, 0, &[])
                .with(10, 1, &[])
                .with(20, 10, &[7])
                .with(21, 10, &[7]);
            for n in 1..=asked(&two) {
                assert_eq!(up_at(&two, n).0, Kin::Unknown, "{n}");
            }
        }

        #[test]
        fn the_run_check_ends_when_its_time_is_up() {
            let p = (100..150).fold(Fake::new().with(77, 1, &[4242]), |p, n| p.with(n, 1, &[]));
            let net = p.0.path().join("net");
            fs::create_dir(&net).unwrap();
            let row = "  0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0\n";
            // Another port's rows, over several pieces of the table.
            let other = row.replace("1F90", "1F91").repeat(3000);
            let table = format!("{}{row}{other}", super::super::linux::HEADER);
            assert!(table.len() > 5 << 16);
            fs::write(net.join("tcp"), table).unwrap();
            let n = Cell::new(0);
            let owner = |cut: u32| {
                n.set(0);
                owner_in(p.0.path(), 8080, 77, &|| {
                    n.set(n.get() + 1);
                    n.get() >= cut
                })
            };
            assert_eq!(owner(u32::MAX), Owner::Ours);
            // Each piece of the table, process and descriptor is a step.
            let whole = n.get();
            assert!(whole > 5 + 51, "{whole}");
            for cut in 1..=whole {
                assert_eq!(owner(cut), Owner::Unknown, "{cut}");
                assert_eq!(n.get(), cut, "it goes on past its time");
            }
        }

        /// What `p` says when `change` happens as the look reaches step `n`.
        fn changed_at(p: &Fake, n: u32, change: impl Fn()) -> Kin {
            let asked = Cell::new(0);
            p.kin_with(&|| {
                asked.set(asked.get() + 1);
                if asked.get() == n {
                    change();
                }
                false
            })
        }

        #[test]
        fn a_companion_that_starts_behind_the_first_reading_is_seen() {
            // Steps 1 and 2 read the two processes there are. The holder
            // starts once both names are listed.
            for n in [1, 2] {
                let p = Fake::new().with(1, 0, &[]).with(10, 1, &[]);
                let at = p.0.path().to_owned();
                let kin = changed_at(&p, n, || Fake::put(&at, 20, 10, 20, &[7]));
                assert_eq!(kin, Kin::Child(20), "{n}");
            }
        }

        #[test]
        fn a_holders_parents_are_read_again_once_its_found() {
            let p = Fake::new()
                .with(1, 0, &[])
                .with(10, 1, &[])
                .with(20, 10, &[])
                .with(30, 1, &[7]);
            // The one descriptor there is, after the four processes: by now
            // 30 is another process, which a companion started.
            let at = p.0.path().to_owned();
            let kin = changed_at(&p, 5, || {
                fs::remove_dir_all(at.join("30")).unwrap();
                Fake::put(&at, 30, 20, 30, &[7]);
            });
            assert_eq!(kin, Kin::Child(20));
        }

        #[test]
        fn a_sockets_holder_is_told_by_its_parents() {
            let lodestar = || Fake::new().with(1, 0, &[]).with(10, 1, &[3]);
            // A companion, what it started, and what lost its parent since.
            assert_eq!(lodestar().with(20, 10, &[7]).kin(), Kin::Child(20));
            let deep = lodestar().with(20, 10, &[]).with(21, 20, &[]);
            assert_eq!(deep.with(22, 21, &[5, 7]).kin(), Kin::Child(20));
            let left = lodestar().with(20, 10, &[]).with(22, 10, &[7]);
            assert_eq!(left.kin(), Kin::Child(22));
            // An app apart from it, whether a companion runs or not.
            let app = || lodestar().with(30, 1, &[]).with(31, 30, &[7]);
            assert_eq!(app().kin(), Kin::Apart);
            assert_eq!(app().with(20, 10, &[4]).kin(), Kin::Apart);
            // One a companion holds too is the companion's.
            assert_eq!(app().with(40, 10, &[7]).kin(), Kin::Child(40));
            // Lodestar's own, which a child it's starting has too.
            let own = Fake::new().with(1, 0, &[]).with(10, 1, &[7]);
            assert_eq!(own.with(20, 10, &[7]).kin(), Kin::Apart);
            // Held by two companions, it's neither's own.
            let two = lodestar().with(20, 10, &[7]).with(21, 10, &[7]);
            assert_eq!(two.kin(), Kin::Child(10));
        }

        #[test]
        fn a_holder_that_isnt_found_is_unknown_while_a_companion_runs() {
            let lodestar = || Fake::new().with(1, 0, &[]).with(10, 1, &[]);
            // Nothing of Lodestar's runs: not found is as before.
            assert_eq!(lodestar().with(30, 1, &[]).kin(), Kin::Apart);
            assert_eq!(lodestar().with(20, 10, &[]).kin(), Kin::Unknown);
            // Descriptors that can't be read, a companion's or an app's.
            assert_eq!(lodestar().with(20, 10, &[7]).closed(20).kin(), Kin::Unknown);
            let app = lodestar().with(20, 10, &[]).with(30, 1, &[7]);
            assert_eq!(app.closed(30).kin(), Kin::Unknown);
            // A holder whose parent has gone, or whose parent's id is
            // another process's by now.
            assert_eq!(lodestar().with(30, 29, &[7]).kin(), Kin::Unknown);
            let reused = lodestar().at(29, 1, 99, &[]).with(30, 29, &[7]);
            assert_eq!(reused.kin(), Kin::Unknown);
            // Not even Lodestar's own process is there to read.
            assert_eq!(Fake::new().with(1, 0, &[]).kin(), Kin::Unknown);
            assert_eq!(Fake::new().kin(), Kin::Unknown);
        }

        #[test]
        fn an_unreadable_proc_is_unknown() {
            let dir = tempfile::tempdir().unwrap();
            assert_eq!(owner_in(dir.path(), 8080, 1, &|| false), Owner::Unknown);
        }

        #[test]
        fn a_child_whose_descriptors_cant_be_read_is_unknown() {
            let dir = tempfile::tempdir().unwrap();
            let net = dir.path().join("net");
            fs::create_dir(&net).unwrap();
            let row = "  0: 0100007F:1F90 00000000:0000 0A 00000000:00000000 00:00000000 00000000  1000        0 4242 1 0 100 0 0 10 0\n";
            fs::write(
                net.join("tcp"),
                format!("{}{row}", super::super::linux::HEADER),
            )
            .unwrap();
            // No /proc/<pid>/fd for the child.
            assert_eq!(owner_in(dir.path(), 8080, 77, &|| false), Owner::Unknown);
            // Nothing on another port.
            assert_eq!(owner_in(dir.path(), 8081, 77, &|| false), Owner::Nobody);
        }
    }
}

#[cfg(windows)]
mod imp {
    use super::Owner;

    pub(super) fn owner(port: u16, pid: u32) -> Owner {
        // The last line says the script ran to its end, so no listeners
        // is told apart from a failed call.
        // No match is an error of category ObjectNotFound; any other error
        // (the cmdlet or its module unavailable) prints no `end`, so it
        // reads as Unknown. No double quotes, which argument quoting could
        // mangle.
        let script = format!(
            "$c = @(Get-NetTCPConnection -State Listen -LocalPort {port} \
             -ErrorAction SilentlyContinue -ErrorVariable e); \
             if (@($e | Where-Object {{ $_.CategoryInfo.Category -ne 'ObjectNotFound' }}).Count) \
             {{ 'failed'; exit }}; \
             $c | ForEach-Object {{ [string]$_.LocalAddress + ' ' + [string]$_.OwningProcess }}; 'end'"
        );
        match crate::supervise::pidfile::windows::powershell(&script) {
            Some(out) => super::windows::judge(&out, pid),
            None => Owner::Unknown,
        }
    }
}

#[cfg(not(any(target_os = "linux", windows)))]
mod imp {
    use super::Owner;

    pub(super) fn owner(_port: u16, _pid: u32) -> Owner {
        Owner::Unknown
    }
}

/// Parsing `/proc/net/tcp`, `tcp6` and `/proc/<pid>/stat`: pure, and
/// tested on every platform.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
mod linux {
    use std::collections::HashMap;
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

    /// The header line of `/proc/net/tcp`.
    #[cfg(test)]
    pub(super) const HEADER: &str = "  sl  local_address rem_address   st tx_queue rx_queue tr tm->when retrnsmt   uid  timeout inode\n";

    /// The `st` of a listening socket.
    const LISTEN: &str = "0A";

    /// The inodes of the listening sockets in a `/proc/net/tcp` (or, with
    /// `v6`, `tcp6`) table that accept connections to `127.0.0.1:port`.
    /// `None` when a row can't be read.
    pub(super) fn listeners(table: &str, v6: bool, port: u16) -> Option<Vec<u64>> {
        let mut found = Vec::new();
        for line in table.lines().skip(1) {
            if line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split_whitespace().collect();
            let (local, st, inode) = (f.get(1)?, f.get(3)?, f.get(9)?);
            if *st != LISTEN {
                continue;
            }
            let (addr, p) = local.split_once(':')?;
            if u16::from_str_radix(p, 16).ok()? != port {
                continue;
            }
            let accepts = if v6 {
                accepts_v6(parse_v6(addr)?)
            } else {
                accepts_v4(parse_v4(addr)?)
            };
            if accepts {
                let inode: u64 = inode.parse().ok()?;
                // A listening socket always has one.
                if inode == 0 {
                    return None;
                }
                found.push(inode);
            }
        }
        Some(found)
    }

    /// Every listening socket on `port`: the address it's bound to, its uid
    /// and its inode. `None` when a row can't be read.
    pub(super) fn bound(table: &str, v6: bool, port: u16) -> Option<Vec<(IpAddr, u32, u64)>> {
        let mut found = Vec::new();
        for line in table.lines().skip(1) {
            if line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split_whitespace().collect();
            let (local, st, uid, inode) = (f.get(1)?, f.get(3)?, f.get(7)?, f.get(9)?);
            let uid: u32 = uid.parse().ok()?;
            if *st != LISTEN {
                continue;
            }
            let (addr, p) = local.split_once(':')?;
            if u16::from_str_radix(p, 16).ok()? != port {
                continue;
            }
            let addr = if v6 {
                IpAddr::V6(parse_v6(addr)?)
            } else {
                IpAddr::V4(parse_v4(addr)?)
            };
            // A listening socket always has one.
            let inode = inode.parse().ok().filter(|i| *i != 0)?;
            found.push((addr, uid, inode));
        }
        Some(found)
    }

    /// The states a live connection's server side is read in: established
    /// (`01`), a handshake not yet accepted (`03`) and half-closed by the
    /// client (`08`). A socket in time-wait has no owner.
    const LIVE: [&str; 3] = ["01", "03", "08"];

    /// See [`super::connection_in_table`].
    pub(super) fn connection(
        table: &str,
        v6: bool,
        server: std::net::SocketAddr,
        client: std::net::SocketAddr,
    ) -> Option<Vec<(u32, u64)>> {
        let all = sides(table, v6, server, client)?.into_iter();
        Some(all.filter(|s| s.live).map(|s| (s.uid, s.inode)).collect())
    }

    /// See [`super::closing_in_table`].
    pub(super) fn closing(
        table: &str,
        v6: bool,
        server: std::net::SocketAddr,
        client: std::net::SocketAddr,
    ) -> Option<bool> {
        let all = sides(table, v6, server, client)?;
        Some(all.iter().any(|s| !s.live))
    }

    /// One socket on the server side of a connection.
    struct Side {
        uid: u32,
        inode: u64,
        /// In one of the [`LIVE`] states.
        live: bool,
    }

    /// Every socket whose local address is `server` and remote address
    /// `client`, whatever its state.
    fn sides(
        table: &str,
        v6: bool,
        server: std::net::SocketAddr,
        client: std::net::SocketAddr,
    ) -> Option<Vec<Side>> {
        let mut found = Vec::new();
        for line in table.lines().skip(1) {
            if line.trim().is_empty() {
                continue;
            }
            let f: Vec<&str> = line.split_whitespace().collect();
            let (local, remote, st, uid, inode) =
                (f.get(1)?, f.get(2)?, f.get(3)?, f.get(7)?, f.get(9)?);
            let uid: u32 = uid.parse().ok()?;
            let inode: u64 = inode.parse().ok()?;
            let local = endpoint(local, v6)?;
            let remote = endpoint(remote, v6)?;
            if same(local, server) && same(remote, client) {
                let live = LIVE.contains(st);
                found.push(Side { uid, inode, live });
            }
        }
        Some(found)
    }

    /// An `address:port` column as the kernel prints it.
    fn endpoint(col: &str, v6: bool) -> Option<std::net::SocketAddr> {
        let (addr, p) = col.split_once(':')?;
        let port = u16::from_str_radix(p, 16).ok()?;
        let ip = if v6 {
            IpAddr::V6(parse_v6(addr)?)
        } else {
            IpAddr::V4(parse_v4(addr)?)
        };
        Some(std::net::SocketAddr::new(ip, port))
    }

    /// The same endpoint, an IPv4-mapped address counting as the IPv4 one.
    fn same(a: std::net::SocketAddr, b: std::net::SocketAddr) -> bool {
        a.port() == b.port() && a.ip().to_canonical() == b.ip().to_canonical()
    }

    /// An address as the kernel prints it: each 32-bit word in the host's
    /// byte order, as eight hex digits.
    fn word(hex: &str) -> Option<[u8; 4]> {
        if hex.len() != 8 {
            return None;
        }
        u32::from_str_radix(hex, 16).ok().map(u32::to_ne_bytes)
    }

    fn parse_v4(hex: &str) -> Option<Ipv4Addr> {
        word(hex).map(Ipv4Addr::from)
    }

    fn parse_v6(hex: &str) -> Option<Ipv6Addr> {
        if hex.len() != 32 {
            return None;
        }
        let mut b = [0u8; 16];
        for i in 0..4 {
            b[i * 4..i * 4 + 4].copy_from_slice(&word(hex.get(i * 8..i * 8 + 8)?)?);
        }
        Some(Ipv6Addr::from(b))
    }

    /// Whether a listener bound here takes connections to `127.0.0.1`.
    pub(super) fn accepts_v4(a: Ipv4Addr) -> bool {
        a == Ipv4Addr::LOCALHOST || a.is_unspecified()
    }

    /// The same for an IPv6 listener: the wildcard (which takes IPv4 too
    /// unless it's v6-only, which can't be seen here, so it counts) and
    /// the mapped forms of the two above.
    pub(super) fn accepts_v6(a: Ipv6Addr) -> bool {
        a.is_unspecified() || a.to_ipv4_mapped().is_some_and(accepts_v4)
    }

    /// The parent in a `/proc/<pid>/stat` line: the second field after the
    /// command name, which is in parentheses and may hold anything, so it's
    /// read from the last `)`.
    pub(super) fn parent(stat: &str) -> Option<u32> {
        let rest = &stat[stat.rfind(')')? + 1..];
        rest.split_whitespace().nth(1)?.parse().ok()
    }

    /// Whether `n` descends from `root` by its parents. The walk is bounded,
    /// so a table read mid-change can't loop.
    pub(super) fn descends(parents: &HashMap<u32, u32>, n: u32, root: u32) -> bool {
        let mut at = n;
        for _ in 0..64 {
            match parents.get(&at) {
                Some(&p) if p == root => return true,
                Some(&p) if p != at && p != 0 => at = p,
                _ => return false,
            }
        }
        false
    }

    /// A process's parent, and when it started, in clock ticks since boot.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) struct Process {
        pub(super) parent: u32,
        pub(super) started: u64,
    }

    /// The same from a `/proc/<pid>/stat` line: fields 4 and 22, counted
    /// as [`parent`] does.
    pub(super) fn process(stat: &str) -> Option<Process> {
        let rest = &stat[stat.rfind(')')? + 1..];
        let mut f = rest.split_whitespace();
        Some(Process {
            parent: f.nth(1)?.parse().ok()?,
            started: f.nth(17)?.parse().ok()?,
        })
    }

    /// The four user ids in a `/proc/<pid>/status` text.
    pub(super) fn uids(status: &str) -> Option<[u32; 4]> {
        let line = status.lines().find_map(|l| l.strip_prefix("Uid:"))?;
        let ids: Vec<u32> = (line.split_whitespace())
            .map(|n| n.parse().ok())
            .collect::<Option<_>>()?;
        ids.try_into().ok()
    }

    /// Where a process's parents lead.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub(super) enum Line {
        /// To `me`, by this direct child of it.
        Child(u32),
        /// To the top, without `me`.
        Apart,
    }

    /// Follows `pid`'s parents as `read` gives them. `None` when they can't
    /// be followed: a parent has gone, or started after its child, so its
    /// id is another process's now.
    pub(super) fn line(me: u32, pid: u32, read: impl Fn(u32) -> Option<Process>) -> Option<Line> {
        let mut at = pid;
        let mut this = read(at)?;
        for _ in 0..256 {
            match this.parent {
                p if p == me => return Some(Line::Child(at)),
                0 | 1 => return Some(Line::Apart),
                p => {
                    let next = read(p)?;
                    if next.started > this.started {
                        return None;
                    }
                    (at, this) = (p, next);
                }
            }
        }
        None
    }

    /// The inode of a `socket:[N]` descriptor link.
    pub(super) fn socket_inode(link: &str) -> Option<u64> {
        link.strip_prefix("socket:[")?
            .strip_suffix(']')?
            .parse()
            .ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn row(local: &str, st: &str, inode: u64) -> String {
            format!(
                "   0: {local} 00000000:0000 {st} 00000000:00000000 00:00000000 00000000  1000        0 {inode} 1 0000000000000000 100 0 0 10 0\n"
            )
        }

        fn hex4(a: Ipv4Addr) -> String {
            format!("{:08X}", u32::from_ne_bytes(a.octets()))
        }

        fn hex6(a: Ipv6Addr) -> String {
            a.octets()
                .chunks(4)
                .map(|w| format!("{:08X}", u32::from_ne_bytes([w[0], w[1], w[2], w[3]])))
                .collect()
        }

        /// A row with both ends, its state and its uid.
        fn conn_row(local: &str, remote: &str, st: &str, uid: u32) -> String {
            format!(
                "   0: {local} {remote} {st} 00000000:00000000 00:00000000 00000000  {uid}        0 77 1 0000000000000000 100 0 0 10 0\n"
            )
        }

        fn end4(a: Ipv4Addr, port: u16) -> String {
            format!("{}:{port:04X}", hex4(a))
        }

        fn end6(a: Ipv6Addr, port: u16) -> String {
            format!("{}:{port:04X}", hex6(a))
        }

        #[test]
        fn the_server_side_of_a_connection_is_read_with_its_uid() {
            let lo = Ipv4Addr::LOCALHOST;
            let server: std::net::SocketAddr = "127.0.0.1:8080".parse().unwrap();
            let client: std::net::SocketAddr = "127.0.0.1:50000".parse().unwrap();
            let t = [
                HEADER.to_owned(),
                // The listener, the client's own end, and the server's.
                conn_row(&end4(lo, 8080), &end4(Ipv4Addr::UNSPECIFIED, 0), "0A", 0),
                conn_row(&end4(lo, 50000), &end4(lo, 8080), "01", 1000),
                conn_row(&end4(lo, 8080), &end4(lo, 50000), "01", 1001),
                // Another client's connection, and an old one in time-wait.
                conn_row(&end4(lo, 8080), &end4(lo, 50001), "01", 1002),
                conn_row(&end4(lo, 8080), &end4(lo, 50000), "06", 0),
            ]
            .concat();
            assert_eq!(
                connection(&t, false, server, client),
                Some(vec![(1001, 77)])
            );
            // Not yet accepted, or half-closed by the client: read too.
            for st in ["03", "08"] {
                let t = [
                    HEADER.to_owned(),
                    conn_row(&end4(lo, 8080), &end4(lo, 50000), st, 7),
                ]
                .concat();
                assert_eq!(connection(&t, false, server, client), Some(vec![(7, 77)]));
            }
            // A dual-stack listener's side shows in tcp6, mapped.
            let mapped = lo.to_ipv6_mapped();
            let t6 = [
                HEADER.to_owned(),
                conn_row(&end6(mapped, 8080), &end6(mapped, 50000), "01", 1003),
            ]
            .concat();
            assert_eq!(
                connection(&t6, true, server, client),
                Some(vec![(1003, 77)])
            );
            let v6s: std::net::SocketAddr = "[::1]:8080".parse().unwrap();
            let v6c: std::net::SocketAddr = "[::1]:50000".parse().unwrap();
            let t6 = [
                HEADER.to_owned(),
                conn_row(
                    &end6(Ipv6Addr::LOCALHOST, 8080),
                    &end6(Ipv6Addr::LOCALHOST, 50000),
                    "01",
                    1004,
                ),
            ]
            .concat();
            assert_eq!(connection(&t6, true, v6s, v6c), Some(vec![(1004, 77)]));
            assert_eq!(connection(&t6, true, server, client), Some(vec![]));
            // A row that can't be read.
            let bad = format!("{HEADER}   0: 0100007F:1F90 zz 01 0:0 00:0 0 1000 0 9\n");
            assert_eq!(connection(&bad, false, server, client), None);
            let bad = format!("{HEADER}   0: 0100007F:1F90 0100007F:C350 01 0:0 00:0 0 x 0 9\n");
            assert_eq!(connection(&bad, false, server, client), None);
        }

        proptest::proptest! {
            /// A connection's server side is found only on an exact match
            /// of both ends, in a live state.
            #[test]
            fn connection_rows_match_both_ends_exactly(
                a in proptest::prelude::any::<[u8; 4]>(),
                b in proptest::prelude::any::<[u8; 4]>(),
                pa in proptest::prelude::any::<u16>(),
                pb in proptest::prelude::any::<u16>(),
                qa in proptest::prelude::any::<[u8; 4]>(),
                qb in proptest::prelude::any::<[u8; 4]>(),
                qpa in proptest::prelude::any::<u16>(),
                qpb in proptest::prelude::any::<u16>(),
                st in proptest::sample::select(vec!["01", "02", "03", "06", "08", "0A"]),
                uid in proptest::prelude::any::<u32>(),
            ) {
                let (sa, sb) = (Ipv4Addr::from(a), Ipv4Addr::from(b));
                let (ra, rb) = (Ipv4Addr::from(qa), Ipv4Addr::from(qb));
                let t = [HEADER.to_owned(), conn_row(&end4(ra, qpa), &end4(rb, qpb), st, uid)].concat();
                let server = std::net::SocketAddr::from((sa, pa));
                let client = std::net::SocketAddr::from((sb, pb));
                let hit = (ra, qpa, rb, qpb) == (sa, pa, sb, pb) && ["01", "03", "08"].contains(&st);
                let want = if hit { vec![(uid, 77)] } else { vec![] };
                proptest::prop_assert_eq!(connection(&t, false, server, client), Some(want));
                // In any other state, it's still told that it's there.
                let ends = (ra, qpa, rb, qpb) == (sa, pa, sb, pb);
                proptest::prop_assert_eq!(closing(&t, false, server, client), Some(ends && !hit));
                // The row's own ends always find it, in a live state.
                let own = connection(
                    &t,
                    false,
                    std::net::SocketAddr::from((ra, qpa)),
                    std::net::SocketAddr::from((rb, qpb)),
                );
                let live = ["01", "03", "08"].contains(&st);
                proptest::prop_assert_eq!(own, Some(if live { vec![(uid, 77)] } else { vec![] }));
                let shut = closing(
                    &t,
                    false,
                    std::net::SocketAddr::from((ra, qpa)),
                    std::net::SocketAddr::from((rb, qpb)),
                );
                proptest::prop_assert_eq!(shut, Some(!live));
            }
        }

        #[test]
        fn ipv4_listeners_that_take_loopback() {
            let t = [
                HEADER.to_owned(),
                row(&format!("{}:1F90", hex4(Ipv4Addr::LOCALHOST)), "0A", 11),
                row(&format!("{}:1F90", hex4(Ipv4Addr::UNSPECIFIED)), "0A", 12),
                // Another loopback address, another port, not listening.
                row(
                    &format!("{}:1F90", hex4(Ipv4Addr::new(127, 0, 0, 2))),
                    "0A",
                    13,
                ),
                row(&format!("{}:1F91", hex4(Ipv4Addr::LOCALHOST)), "0A", 14),
                row(&format!("{}:1F90", hex4(Ipv4Addr::LOCALHOST)), "01", 15),
            ]
            .concat();
            assert_eq!(listeners(&t, false, 8080), Some(vec![11, 12]));
            assert_eq!(listeners(&t, false, 8081), Some(vec![14]));
            assert_eq!(listeners(&t, false, 9), Some(vec![]));
        }

        #[test]
        fn ipv6_listeners_that_take_loopback() {
            let mapped: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
            let t = [
                HEADER.to_owned(),
                row(&format!("{}:1F90", hex6(Ipv6Addr::UNSPECIFIED)), "0A", 21),
                row(&format!("{}:1F90", hex6(mapped)), "0A", 22),
                // ::1 doesn't take 127.0.0.1.
                row(&format!("{}:1F90", hex6(Ipv6Addr::LOCALHOST)), "0A", 23),
            ]
            .concat();
            assert_eq!(listeners(&t, true, 8080), Some(vec![21, 22]));
        }

        #[test]
        fn bound_listeners_carry_their_uid() {
            let mapped: Ipv6Addr = "::ffff:127.0.0.1".parse().unwrap();
            let mut t4 = [
                HEADER.to_owned(),
                row(&format!("{}:1F90", hex4(Ipv4Addr::LOCALHOST)), "0A", 11),
                row(&format!("{}:1F90", hex4(Ipv4Addr::LOCALHOST)), "01", 12),
                row(&format!("{}:1F91", hex4(Ipv4Addr::UNSPECIFIED)), "0A", 13),
            ]
            .concat();
            assert_eq!(
                bound(&t4, false, 8080),
                Some(vec![(IpAddr::V4(Ipv4Addr::LOCALHOST), 1000, 11)])
            );
            assert_eq!(
                bound(&t4, false, 8081),
                Some(vec![(IpAddr::V4(Ipv4Addr::UNSPECIFIED), 1000, 13)])
            );
            let t6 = [
                HEADER.to_owned(),
                row(&format!("{}:1F90", hex6(mapped)), "0A", 21),
                row(&format!("{}:1F90", hex6(Ipv6Addr::LOCALHOST)), "0A", 22),
            ]
            .concat();
            assert_eq!(
                bound(&t6, true, 8080),
                Some(vec![
                    (IpAddr::V6(mapped), 1000, 21),
                    (IpAddr::V6(Ipv6Addr::LOCALHOST), 1000, 22)
                ])
            );
            // A uid that isn't a number can't be read.
            t4.push_str("   1: 0100007F:1F90 00000000:0000 0A 0:0 00:0 0 x 0 99\n");
            assert_eq!(bound(&t4, false, 8080), None);
        }

        #[test]
        fn a_table_that_cant_be_read_is_none() {
            // An address that isn't hex, a row cut short, a listener with
            // no inode.
            let bad = [
                format!("{HEADER}   0: zz:1F90 00000000:0000 0A x x x 0 0 5\n"),
                format!("{HEADER}   0: 0100007F:1F90 00000000:0000 0A\n"),
                format!("{HEADER}{}", row("0100007F:1F90", "0A", 0)),
            ];
            for t in &bad {
                assert_eq!(listeners(t, false, 8080), None, "{t}");
            }
        }

        #[test]
        fn the_parent_is_read_after_the_name() {
            assert_eq!(parent("42 (a) b) S 7 77 77 0 -1"), Some(7));
            assert_eq!(parent("42 (qbittorrent-nox) S 1 42 42 0"), Some(1));
            assert_eq!(parent("garbage"), None);
            // 50 → 45 → 40: descends from 40, not from 41.
            let parents = HashMap::from([(50, 45), (45, 40), (40, 1), (60, 1)]);
            assert!(descends(&parents, 50, 40) && descends(&parents, 45, 40));
            assert!(!descends(&parents, 60, 40) && !descends(&parents, 50, 41));
            // A loop in a table read mid-change ends.
            let looped = HashMap::from([(5, 6), (6, 5)]);
            assert!(!descends(&looped, 5, 40));
            assert_eq!(socket_inode("socket:[4242]"), Some(4242));
            assert_eq!(socket_inode("pipe:[1]"), None);
        }
    }
}

/// Reading `Get-NetTCPConnection`'s lines: pure, and tested everywhere.
#[cfg_attr(not(windows), allow(dead_code))]
mod windows {
    use std::net::IpAddr;

    use super::Owner;

    /// One `<address> <pid>` line per listener on the port, then `end`.
    pub(super) fn judge(out: &str, pid: u32) -> Owner {
        let mut lines: Vec<&str> = out
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .collect();
        if lines.pop() != Some("end") {
            return Owner::Unknown;
        }
        let mut any = false;
        for line in lines {
            let Some((addr, owner)) = line.split_once(' ') else {
                return Owner::Unknown;
            };
            let (Ok(addr), Ok(owner)) = (addr.parse::<IpAddr>(), owner.trim().parse::<u32>())
            else {
                return Owner::Unknown;
            };
            let accepts = match addr {
                IpAddr::V4(a) => super::linux::accepts_v4(a),
                IpAddr::V6(a) => super::linux::accepts_v6(a),
            };
            if !accepts {
                continue;
            }
            any = true;
            if owner != pid {
                return Owner::Other;
            }
        }
        if any { Owner::Ours } else { Owner::Nobody }
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn listeners_are_judged_by_their_owner() {
            assert_eq!(judge("127.0.0.1 40\nend\n", 40), Owner::Ours);
            assert_eq!(judge("0.0.0.0 40\n:: 40\r\nend\r\n", 40), Owner::Ours);
            assert_eq!(judge("127.0.0.1 40\n0.0.0.0 41\nend", 40), Owner::Other);
            assert_eq!(judge("::ffff:127.0.0.1 41\nend", 40), Owner::Other);
            // ::1 and another address don't take 127.0.0.1.
            assert_eq!(judge("::1 41\n10.0.0.5 41\nend", 40), Owner::Nobody);
            assert_eq!(judge("end", 40), Owner::Nobody);
            // A call that didn't finish, or lines that don't parse.
            assert_eq!(judge("127.0.0.1 40\n", 40), Owner::Unknown);
            assert_eq!(judge("", 40), Owner::Unknown);
            assert_eq!(judge("localhost 40\nend", 40), Owner::Unknown);
            assert_eq!(judge("127.0.0.1 x\nend", 40), Owner::Unknown);
        }
    }
}
