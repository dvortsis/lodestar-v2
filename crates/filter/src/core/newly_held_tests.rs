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
//! Every torrent is judged four times, with the extra tokens, with fewer of
//! them ([`Extras::Spelled`], [`Extras::Words`]) and with none made or
//! charged for, by the shipped lists and the default switches. So one that
//! only their cost holds as too large to judge counts too. Each part's
//! counts are what it adds to the one before. Your exceptions and own
//! lists aren't read.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use lodestar_store::{FilesBound, Store, StoreConfig};

use super::*;
use crate::normalize::{EXTRAS, Extras};

/// The readings compared, each with the one before, and what it adds.
const PARTS: [(Extras, Extras, &str); 3] = [
    (Extras::Words, Extras::None, "words by themselves"),
    (
        Extras::Spelled,
        Extras::Words,
        "spelled-out words and split ones",
    ),
    (Extras::All, Extras::Spelled, "what X-filter19-fix-c adds"),
];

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

/// The rule that holds each of `batch` in each reading, by [`Extras`].
fn judged(core: &Core, batch: &[Torrent]) -> [Vec<Option<CoreRule>>; 4] {
    let judge = |extras: Extras| {
        // Before this thread's tokenizers plan anything.
        EXTRAS.set(extras);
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
        [Extras::None, Extras::Words, Extras::Spelled, Extras::All]
            .map(|extras| s.spawn(move || judge(extras)))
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
        println!("judged {}", self.judged);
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

/// Ordinary names full of characters on their own, the same for a seed:
/// initials, chess moves, formulas, digits, versions, dates, episode
/// codes, letters of other scripts and words spelled with dots, among
/// ordinary words.
struct MadeUp(u64);

impl MadeUp {
    const WORDS: &[&str] = &[
        "garden",
        "river",
        "winter",
        "orchestra",
        "journey",
        "machine",
        "summer",
        "history",
        "mountain",
        "island",
        "secret",
        "agent",
        "planet",
        "ocean",
        "station",
        "letters",
        "music",
        "theatre",
        "coffee",
        "kitchen",
        "engine",
        "science",
        "guitar",
        "painting",
        "castle",
        "desert",
        "northern",
        "silver",
        "bridge",
        "library",
        "football",
        "weather",
        "Straße",
        "été",
        "niño",
        "żółty",
        "зима",
        "музыка",
        "κήπος",
        "日本",
        "東京",
        "مدينة",
    ];
    const SCRIPTS: &[(char, char)] = &[
        ('А', 'Я'),
        ('Α', 'Ω'),
        ('א', 'ת'),
        ('ا', 'ي'),
        ('ア', 'ン'),
        ('一', '龥'),
    ];

    fn below(&mut self, n: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.wrapping_mul(0x2545_F491_4F6C_DD1D) % n
    }

    fn of<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.below(from.len() as u64) as usize]
    }

    fn some<T>(&mut self, from: u64, to: u64, mut one: impl FnMut(&mut Self) -> T) -> Vec<T> {
        let n = from + self.below(to - from + 1);
        (0..n).map(|_| one(self)).collect()
    }

    fn part(&mut self) -> String {
        const UPPER: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZ";
        const MIXED: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789@$";
        let gap = self.of(&[".", ".", " ", ". ", "-", "_", " - "]);
        let number = |r: &mut Self, n| r.below(n).to_string();
        match self.below(12) {
            0 => self
                .some(1, 5, |r| char::from(r.of(UPPER)).to_string())
                .join(gap),
            1 => {
                let square = |r: &mut Self| {
                    let piece = r.of(&["", "", "N", "B", "R", "Q", "K"]);
                    let takes = r.of(&["", "", "x"]);
                    let apart = r.of(&["", "", " "]);
                    let file = char::from(r.of(b"abcdefgh"));
                    format!("{piece}{takes}{file}{apart}{}", 1 + r.below(8))
                };
                let mut turn = 0;
                let moves = self.some(1, 6, |r| {
                    turn += 1;
                    format!("{turn}. {} {}", square(r), square(r))
                });
                moves.join(" ")
            }
            2 => {
                let elements = [
                    "C", "H", "O", "N", "S", "P", "F", "I", "K", "Na", "Cl", "Fe",
                ];
                let atoms = self.some(2, 5, |r| {
                    let n = r.of(&["", "", "2", "3", "4", "5", "6"]);
                    format!("{}{n}", r.of(&elements))
                });
                atoms.join(self.of(&["", "", " "]))
            }
            3 => self.some(1, 6, |r| number(r, 10)).join(gap),
            4 => self
                .some(2, 8, |r| char::from(r.of(MIXED)).to_string())
                .join(gap),
            5 => format!("v{}", self.some(2, 4, |r| number(r, 20)).join(".")),
            6 => [
                1 + self.below(31),
                1 + self.below(12),
                1950 + self.below(80),
            ]
            .map(|n| n.to_string())
            .join(gap),
            7 => format!("S {} E {}", self.below(30), self.below(30)),
            8 => {
                let (from, to) = self.of(Self::SCRIPTS);
                let span = u64::from(to as u32 - from as u32 + 1);
                let letters = self.some(1, 6, |r| {
                    char::from_u32(from as u32 + r.below(span) as u32).map(String::from)
                });
                letters.into_iter().flatten().collect::<Vec<_>>().join(gap)
            }
            9 => {
                let word = self.of(Self::WORDS);
                word.chars().map(String::from).collect::<Vec<_>>().join(gap)
            }
            10 => {
                let letters = self.some(1, 3, |r| char::from(r.of(UPPER)).to_string());
                format!("{}{}", letters.concat(), self.below(400))
            }
            _ => self.of(Self::WORDS).to_uppercase(),
        }
    }

    fn name(&mut self) -> String {
        let mut parts = self.some(1, 4, Self::part);
        parts.push(self.of(Self::WORDS).to_owned());
        if self.below(3) == 0 {
            parts.push((1 + self.below(20)).to_string());
        }
        let gap = self.of(&[" ", ".", " - ", "_"]);
        let first = self.below(parts.len() as u64) as usize;
        parts.rotate_left(first);
        parts.join(gap)
    }
}

/// How many extra tokens each of `names` has with `extras`, and the numbers
/// in it that are ages.
fn read_with(core: &Core, names: &[String], extras: Extras) -> Vec<(usize, Vec<u32>)> {
    let read = || {
        EXTRAS.set(extras);
        let read = |name: &String| {
            let (mut tokens, mut flags) = (Vec::new(), Vec::new());
            normalize::all_tokens(name, &mut tokens);
            core.flags_of(&tokens, &mut flags);
            let s = core.signals(&tokens, &flags, &Neutral::default(), &mut Vec::new());
            (tokens.iter().filter(|t| t.extra()).count(), s.ages)
        };
        names.iter().map(read).collect()
    };
    std::thread::scope(|s| s.spawn(read).join().expect("read"))
}

/// None of `n` made-up names is held only by its extra tokens, and next to
/// none has a number they make an age.
fn made_up_names_hold_nothing_new(n: usize) {
    let core = shipped();
    let mut made = MadeUp(0x19);
    let (mut extras, mut aged) = (0, 0);
    for start in (0..n).step_by(50_000) {
        let names: Vec<String> = (start..n.min(start + 50_000))
            .map(|_| made.name())
            .collect();
        let [words, all] = [Extras::Words, Extras::All].map(|e| read_with(&core, &names, e));
        for ((words, all), name) in words.iter().zip(&all).zip(&names) {
            extras += usize::from(all.0 > words.0);
            if all.1.iter().any(|p| !words.1.contains(p)) {
                aged += 1;
                println!("AGE {name}");
            }
        }
        for content_type in [ContentType::Video, ContentType::Adult] {
            let batch: Vec<Torrent> = names
                .iter()
                .map(|name| Torrent {
                    name: name.clone(),
                    files: Vec::new(),
                    content_type,
                })
                .collect();
            let by = judged(&core, &batch);
            for (i, name) in names.iter().enumerate() {
                assert_eq!(by[3][i], by[0][i], "{name}");
            }
        }
    }
    // Many do have some of the later parts' ([`PARTS`]).
    assert!(extras > n / 50, "{extras} of {n}");
    assert!(aged <= n / 5_000, "{aged} of {n}");
    println!("{n} names, {extras} with extra tokens: none newly held, {aged} with a new age");
}

#[test]
fn a_few_made_up_names_hold_nothing_new() {
    made_up_names_hold_nothing_new(10_000);
}

#[test]
#[ignore = "a million names: about a minute in release"]
fn a_million_made_up_names_hold_nothing_new() {
    made_up_names_hold_nothing_new(1_000_000);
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
        let mut counts = <[Counts; 3]>::default();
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
            let by = judged(&core, &batch);
            for (counts, (now, before, part)) in counts.iter_mut().zip(PARTS) {
                let pairs = by[now as usize].iter().zip(&by[before as usize]);
                for (name, (now, before)) in names.iter().zip(pairs) {
                    if counts.add(*now, *before) {
                        println!("NEW by {part}: {name}");
                    }
                }
            }
        }
        for (counts, (.., part)) in counts.iter().zip(PARTS) {
            println!("\n{part}");
            counts.print();
            assert_eq!(counts.released, 0);
        }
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
    let mut counts = <[Counts; 3]>::default();
    // Every part counts every torrent.
    let mut unread = 0;
    let started = Instant::now();
    let (mut after, mut said, mut passed) = (0, started, 0u64);
    let whole = loop {
        let read = counts[0].judged + unread;
        if read >= most || started.elapsed().as_secs() >= seconds {
            break false;
        }
        // One in `every`, counted from the first.
        let mut ids = Vec::new();
        let left = most - read;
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
                unread += 1;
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
        let by = judged(&core, &batch);
        for (counts, (now, before, _)) in counts.iter_mut().zip(PARTS) {
            for (now, before) in by[now as usize].iter().zip(&by[before as usize]) {
                counts.add(*now, *before);
            }
        }
        if said.elapsed().as_secs() >= 30 {
            println!("{} so far", counts[0].judged);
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
    println!("couldn't be read {unread}");
    for (counts, (.., part)) in counts.iter().zip(PARTS) {
        println!("\n{part}");
        counts.print();
        assert_eq!(counts.released, 0);
    }
}
