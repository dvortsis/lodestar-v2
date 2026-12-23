//! What the extra tokens ([`crate::normalize::Kind`]) newly hold, over a
//! list of names or a whole library: run by hand, before a release.
//!
//! ```sh
//! # Names, one a line: prints each one newly held.
//! LODESTAR_NAMES=names.txt cargo test --release -p lodestar-filter --lib \
//!   newly_held_names -- --ignored --nocapture
//! # A copy of a library, at this build's schema, in a folder of its own
//! # and new for each run (with the app running,
//! # sqlite3 lodestar.db ".backup copy/lodestar.db"; stopped, cp does).
//! # Prints counts by rule, never a name, a hash or a path.
//! LODESTAR_LIBRARY=copy/lodestar.db cargo test --release -p lodestar-filter --lib \
//!   newly_held_in_a_library -- --ignored --nocapture
//! ```
//!
//! The library's run can be cut short, and its counts still hold for what
//! it judged: `LODESTAR_EVERY=100` judges one torrent in 100, spread over
//! the whole library, `LODESTAR_TORRENTS=1000000` stops after that many
//! and `LODESTAR_SECONDS=3600` after that long (checked every 1,000).
//!
//! Every torrent is judged twice, with the extra tokens and with none made
//! or charged for, by the shipped lists and the default switches. So one
//! that only their cost holds as too large to judge counts too. Your
//! exceptions and own lists aren't read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use lodestar_store::{FilesBound, Store, StoreConfig};

use super::*;

struct Torrent {
    name: String,
    files: Vec<FileInfo>,
    content_type: ContentType,
}

fn shipped() -> Core {
    Core::new(
        Lists::shipped().unwrap(),
        CsList::default(),
        Switches::default(),
    )
}

/// The rule that holds each of `batch`, now and with no extra tokens.
fn judged(core: &Core, batch: &[Torrent]) -> [Vec<Option<CoreRule>>; 2] {
    let judge = |without: bool| {
        // Before this thread's tokenizers plan anything.
        normalize::NO_EXTRAS.set(without);
        batch
            .iter()
            .map(|t| {
                let item = Item {
                    hashes: &[],
                    name: &t.name,
                    files: &t.files,
                    content_type: t.content_type,
                };
                core.verdict(&item).map(|h| h.rule)
            })
            .collect::<Vec<_>>()
    };
    std::thread::scope(|s| {
        [false, true]
            .map(|without| s.spawn(move || judge(without)))
            .map(|t| t.join().expect("judged"))
    })
}

#[derive(Default)]
struct Counts {
    judged: u64,
    before: BTreeMap<&'static str, u64>,
    newly: BTreeMap<&'static str, u64>,
    /// Held before by another rule.
    moved: BTreeMap<&'static str, u64>,
    released: u64,
    unread: u64,
}

impl Counts {
    /// Counts one torrent's two judgments: whether it's newly held.
    fn add(&mut self, now: Option<CoreRule>, before: Option<CoreRule>) -> bool {
        self.judged += 1;
        if let Some(rule) = before {
            *self.before.entry(rule.id()).or_default() += 1;
        }
        match (now, before) {
            (Some(now), None) => *self.newly.entry(now.id()).or_default() += 1,
            (Some(now), Some(before)) if now != before => {
                *self.moved.entry(now.id()).or_default() += 1;
            }
            (None, Some(_)) => self.released += 1,
            _ => {}
        }
        now.is_some() && before.is_none()
    }

    fn print(&self) {
        println!("judged {}, couldn't be read {}", self.judged, self.unread);
        for (what, counts) in [
            ("held before", &self.before),
            ("newly held", &self.newly),
            ("held by another rule now", &self.moved),
        ] {
            println!("{what}: {}", counts.values().sum::<u64>());
            for (rule, n) in counts {
                println!("  {rule}: {n}");
            }
        }
        // Extra tokens only add evidence.
        println!("no longer held: {}", self.released);
    }
}

#[test]
fn counts_by_rule() {
    use CoreRule::{Cs0a, Cs4a};
    let mut c = Counts::default();
    let newly = [
        (None, None),
        (Some(Cs4a), None),
        (Some(Cs4a), Some(Cs4a)),
        (Some(Cs0a), Some(Cs4a)),
        (None, Some(Cs0a)),
    ]
    .map(|(now, before)| c.add(now, before));
    assert_eq!(newly, [false, true, false, false, false]);
    assert_eq!((c.judged, c.released), (5, 1));
    let of = |m: &BTreeMap<&'static str, u64>| m.clone().into_iter().collect::<Vec<_>>();
    assert_eq!(of(&c.before), [(Cs0a.id(), 1), (Cs4a.id(), 2)]);
    assert_eq!(of(&c.newly), [(Cs4a.id(), 1)]);
    assert_eq!(of(&c.moved), [(Cs0a.id(), 1)]);
}

/// Every name in `LODESTAR_NAMES`, a line each, as Video and as Adult.
#[test]
#[ignore = "run by hand over a list of names: LODESTAR_NAMES"]
fn newly_held_names() {
    let path = std::env::var("LODESTAR_NAMES").expect("LODESTAR_NAMES names a file");
    let core = shipped();
    let names = std::fs::read_to_string(path).unwrap();
    let names: Vec<&str> = names.lines().filter(|n| !n.is_empty()).collect();
    for content_type in [ContentType::Video, ContentType::Adult] {
        let mut counts = Counts::default();
        println!("\nas {}", content_type.as_str());
        for names in names.chunks(50_000) {
            let batch: Vec<Torrent> = names
                .iter()
                .map(|&name| Torrent {
                    name: name.to_owned(),
                    files: Vec::new(),
                    content_type,
                })
                .collect();
            let [now, before] = judged(&core, &batch);
            for ((name, now), before) in names.iter().zip(now).zip(before) {
                if counts.add(now, before) {
                    println!("NEW {name}");
                }
            }
        }
        counts.print();
        assert_eq!(counts.released, 0);
    }
}

/// `path`, if nothing has it open: SQLite keeps files beside a database in
/// use, and a reader could write to them.
fn a_copy(path: &Path) -> Option<&Path> {
    let beside = |end: &str| {
        let mut p = path.as_os_str().to_owned();
        p.push(end);
        PathBuf::from(p).exists()
    };
    (path.is_file() && !beside("-wal") && !beside("-shm")).then_some(path)
}

/// The number `name` is set to, if it is.
fn number(name: &str) -> Option<u64> {
    let set = std::env::var(name).ok()?;
    let Ok(n) = set.parse::<u64>() else {
        println!("{name} isn't a number");
        panic!();
    };
    Some(n)
}

#[test]
#[ignore = "run by hand over a copy of a library: LODESTAR_LIBRARY"]
fn newly_held_in_a_library() {
    // Whatever fails, only where it did is printed.
    std::panic::set_hook(Box::new(|p| {
        if let Some(at) = p.location() {
            eprintln!("stopped at {}:{}", at.file(), at.line());
        }
    }));
    let Some(path) = std::env::var_os("LODESTAR_LIBRARY").map(PathBuf::from) else {
        println!("LODESTAR_LIBRARY names no library");
        panic!();
    };
    let Some(path) = a_copy(&path) else {
        println!("no library there, or it's in use or was read here before: make a new copy");
        panic!();
    };
    let Ok(mut store) = Store::open_reader(path, StoreConfig::default()) else {
        println!("this build can't open the library: its schema may be another version's");
        panic!();
    };
    let bound = FilesBound {
        files: MAX_FILES,
        path_bytes: 32 << 20,
        segments: 2_000_000,
        raw_bytes: 64 << 20,
    };
    let every = number("LODESTAR_EVERY").unwrap_or(1).max(1);
    let most = number("LODESTAR_TORRENTS").unwrap_or(u64::MAX);
    let seconds = number("LODESTAR_SECONDS").unwrap_or(u64::MAX);
    let core = shipped();
    let mut counts = Counts::default();
    let started = Instant::now();
    let (mut after, mut said, mut passed) = (0, started, 0u64);
    let whole = loop {
        if counts.judged + counts.unread >= most || started.elapsed().as_secs() >= seconds {
            break false;
        }
        // One in `every`, counted from the first.
        let mut ids = Vec::new();
        let left = most - counts.judged - counts.unread;
        while (ids.len() as u64) < left.min(1_000) {
            let next = store.ids_after(after, 1_000).unwrap();
            let Some(&last) = next.last() else { break };
            for id in next {
                if ids.len() as u64 == left.min(1_000) {
                    break;
                }
                after = id;
                if passed.is_multiple_of(every) {
                    ids.push(id);
                }
                passed += 1;
            }
            debug_assert!(after <= last);
        }
        if ids.is_empty() {
            break true;
        }
        let mut batch = Vec::with_capacity(ids.len());
        for id in ids {
            let (Ok(Some(row)), Ok(Some(tree)), Ok(content_type)) = (
                store.torrent_any(id),
                store.files_bounded(id, &bound),
                store.content_type(id),
            ) else {
                counts.unread += 1;
                continue;
            };
            let layout = lodestar_store::hold_sig::layout(row.piece_len, row.flags);
            batch.push(Torrent {
                files: lodestar_classify::file_infos(&tree.files, tree.encoding, layout),
                name: row.name,
                content_type: content_type
                    .and_then(ContentType::from_code)
                    .unwrap_or(ContentType::Other),
            });
        }
        let [now, before] = judged(&core, &batch);
        for (now, before) in now.into_iter().zip(before) {
            counts.add(now, before);
        }
        if said.elapsed().as_secs() >= 30 {
            println!("{} so far", counts.judged);
            said = Instant::now();
        }
    };
    let to = if whole {
        "the end of the library"
    } else {
        "where it was told to stop"
    };
    println!(
        "read to {to}: one torrent in {every}, in {:.0?}",
        started.elapsed()
    );
    counts.print();
    assert_eq!(counts.released, 0);
}
