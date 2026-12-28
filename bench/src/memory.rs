//! What a benchmark's own process holds in memory, and in which kind of
//! page (X-bench-10m-honest). Linux only: everything is `None` elsewhere.
//!
//! `VmRSS` is every page of the process that is in memory. The kernel
//! gives it in three parts (`/proc/self/status`):
//!
//! - **anonymous** (`RssAnon`): the process's own memory, its heap and
//!   stacks. Only the process can give it back.
//! - **shared** (`RssShmem`): shared memory and files on a `tmpfs`.
//! - **mapped files** (`RssFile`): pages of files the process reads
//!   through a mapping: the store, both indexes, the program itself. The
//!   system drops them when it needs the memory and reads them again
//!   later, so how many are in memory depends on what else runs there.
//!
//! `/proc/self/smaps` says which file each mapped page belongs to
//! ([`Mapped`]).

use std::path::Path;

/// One reading, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Memory {
    /// `VmRSS`: the three below together.
    pub resident: u64,
    /// `RssAnon`.
    pub own: u64,
    /// `RssShmem`.
    pub shared: u64,
    /// `RssFile`.
    pub files: u64,
}

/// Resident pages of mapped files, by what the file is. Their sum is about
/// [`Memory::files`]: the two are read one after the other, and pages come
/// and go between.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Mapped {
    /// The SQLite store, its WAL's shared index included.
    pub store: u64,
    /// The torrent index.
    pub torrent_index: u64,
    /// The file index (`files/` in the torrent index's folder).
    pub file_index: u64,
    /// The program, its libraries, the title list suggestions come from
    /// and anything else.
    pub rest: u64,
}

/// This process's memory now.
pub fn read() -> Option<Memory> {
    parse_status(&std::fs::read_to_string("/proc/self/status").ok()?)
}

/// This process's `VmRSS` now.
pub fn resident() -> Option<u64> {
    read().map(|m| m.resident)
}

/// This process's mapped files now, for a store at `db` and an index at
/// `index` (both as the process opened them, resolved).
pub fn read_mapped(db: &Path, index: &Path) -> Option<Mapped> {
    let smaps = std::fs::read_to_string("/proc/self/smaps").ok()?;
    Some(parse_smaps(&smaps, db, index))
}

fn parse_status(status: &str) -> Option<Memory> {
    let bytes =
        |field: &str| -> Option<u64> { kib(status.lines().find_map(|l| l.strip_prefix(field))?) };
    Some(Memory {
        resident: bytes("VmRSS:")?,
        own: bytes("RssAnon:")?,
        shared: bytes("RssShmem:")?,
        files: bytes("RssFile:")?,
    })
}

/// `"   1234 kB"` in bytes.
fn kib(value: &str) -> Option<u64> {
    let n: u64 = value.trim().strip_suffix("kB")?.trim().parse().ok()?;
    n.checked_mul(1024)
}

fn parse_smaps(smaps: &str, db: &Path, index: &Path) -> Mapped {
    let db = db.to_string_lossy();
    let torrents = format!("{}/", index.to_string_lossy().trim_end_matches('/'));
    let files = format!("{torrents}files/");
    let titles = format!("{torrents}{}/", crate::dataset::TITLES);
    let mut out = Mapped::default();
    // The mapping being read: whether it's of a file, and its pages.
    let mut path: Option<&str> = None;
    let (mut resident, mut own) = (0, 0);
    let mut add = |path: Option<&str>, resident: u64, own: u64| {
        let Some(path) = path else { return };
        // A private mapping's changed pages are the process's own memory
        // (`RssAnon`), whatever file they began as.
        let pages = resident.saturating_sub(own);
        if path.starts_with(&files) {
            out.file_index += pages;
        } else if path.starts_with(&torrents) && !path.starts_with(&titles) {
            out.torrent_index += pages;
        } else if path
            .strip_prefix(&*db)
            .is_some_and(|rest| matches!(rest, "" | "-wal" | "-shm"))
        {
            out.store += pages;
        } else {
            out.rest += pages;
        }
    };
    for line in smaps.lines() {
        if let Some(name) = mapping(line) {
            add(path, resident, own);
            (path, resident, own) = (name.filter(|n| is_file(n)), 0, 0);
        } else if let Some(v) = line.strip_prefix("Rss:") {
            resident = kib(v).unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("Anonymous:") {
            own = kib(v).unwrap_or(0);
        }
    }
    add(path, resident, own);
    out
}

/// A mapping's first line (`start-end perms offset dev inode  name`), as
/// its name (`Some(None)` for one without): `None` for any other line. A
/// file removed since it was mapped keeps its name: the kernel's
/// ` (deleted)` is taken off.
fn mapping(line: &str) -> Option<Option<&str>> {
    let mut rest = line;
    for field in 0..5 {
        let (word, after) = match rest.split_once(' ') {
            Some((w, a)) => (w, a.trim_start()),
            None => (rest, ""),
        };
        let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_hexdigit());
        if field == 0 && !word.split_once('-').is_some_and(|(a, b)| hex(a) && hex(b)) {
            return None;
        }
        rest = after;
    }
    let name = rest.strip_suffix(" (deleted)").unwrap_or(rest);
    Some((!name.is_empty()).then_some(name))
}

/// Whether a mapping's name is a file's: not `[heap]` and the like, and not
/// shared memory, which the kernel also names by a path.
fn is_file(name: &str) -> bool {
    name.starts_with('/')
        && !["/dev/zero", "/dev/shm/", "/memfd:", "/SYSV"]
            .iter()
            .any(|shared| name.starts_with(shared))
}

#[cfg(test)]
mod tests {
    use super::*;

    const KIB: u64 = 1024;

    #[test]
    fn a_status_is_read_in_its_parts() {
        let status = "Name:\tsearch-bench\nVmHWM:\t  900 kB\nVmRSS:\t  700 kB\n\
                      RssAnon:\t  400 kB\nRssFile:\t  290 kB\nRssShmem:\t  10 kB\n";
        assert_eq!(
            parse_status(status),
            Some(Memory {
                resident: 700 * KIB,
                own: 400 * KIB,
                shared: 10 * KIB,
                files: 290 * KIB,
            })
        );
        // A part missing is no reading, never a zero.
        assert_eq!(parse_status(&status.replace("RssShmem", "Other")), None);
        assert_eq!(parse_status(""), None);
    }

    fn block(name: &str, rss: u64, anonymous: u64) -> String {
        format!(
            "7f0a1c000000-7f0a1c200000 r--s 00000000 08:01 123456                     {name}\n\
             Size:               2048 kB\nRss:                {rss} kB\nPss:                {rss} kB\n\
             Anonymous:          {anonymous} kB\nVmFlags: rd mr mw me ms sd\n"
        )
    }

    #[test]
    fn mapped_files_are_told_apart() {
        let smaps = [
            block("/d/bench.db", 100, 0),
            block("/d/bench.db-shm", 8, 0),
            block("/d/index/v10-t2/ab12.idx", 30, 0),
            block("/d/index/v10-t2/ab12.store (deleted)", 20, 0),
            block("/d/index/v10-t2/files/cd34.idx", 7, 0),
            // The title list is in the index's folder, but no part of it.
            block("/d/index/v10-t2/titles/set-1-2.fst", 6, 0),
            // Neither the store nor the index, though the names begin alike.
            block("/d/bench.db.old", 1, 0),
            block("/d/index/v10-t20/x.idx", 2, 0),
            // A library: its changed pages are the process's own.
            block("/usr/lib/a name with spaces.so", 12, 5),
            // Not files at all.
            block("[heap]", 5000, 5000),
            block("", 6000, 6000),
            block("/dev/zero (deleted)", 400, 0),
            block("/memfd:x (deleted)", 400, 0),
        ]
        .concat();
        assert_eq!(
            parse_smaps(
                &smaps,
                Path::new("/d/bench.db"),
                Path::new("/d/index/v10-t2")
            ),
            Mapped {
                store: 108 * KIB,
                torrent_index: 50 * KIB,
                file_index: 7 * KIB,
                rest: 16 * KIB,
            }
        );
        assert_eq!(
            parse_smaps("", Path::new("/d/bench.db"), Path::new("/d/index")),
            Mapped::default()
        );
    }

    /// The kernel's own text: a file this process maps shows up, and the
    /// parts add up to the whole.
    #[cfg(target_os = "linux")]
    #[test]
    fn this_process_reads_itself() {
        let m = read().expect("/proc/self/status");
        assert!(m.own > 0 && m.files > 0, "{m:?}");
        let sum = m.own + m.shared + m.files;
        assert!(sum.abs_diff(m.resident) < 1 << 20, "{m:?}");
        let exe = std::env::current_exe().unwrap().canonicalize().unwrap();
        // The program itself, standing in for a store.
        let mapped = read_mapped(&exe, Path::new("/nonexistent")).expect("/proc/self/smaps");
        assert!(mapped.store > 0 && mapped.rest > 0, "{mapped:?}");
        assert_eq!((mapped.torrent_index, mapped.file_index), (0, 0));
    }
}
