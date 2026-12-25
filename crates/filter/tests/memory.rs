//! A judgment keeps to its share of memory (`lodestar_filter::memory`),
//! whatever it reads: what it holds at once, counted by the allocator (a
//! buffer that grows as its old and its new block together), is at most its
//! share and what one text needs. With room for all of it, its verdict is
//! the one it gives without a share.

use lodestar_classify::{FileInfo, classify};
use lodestar_filter::memory::{Judgment, within};
use lodestar_filter::{
    Action, Core, CsList, Engine, Facts, Item, Lists, Switches, TermSet, UserRule, Verdict,
};
use lodestar_search::parse;
use peak_alloc::PeakAlloc;
use proptest::prelude::*;

#[global_allocator]
static ALLOC: PeakAlloc = PeakAlloc;

const MIB: usize = 1 << 20;
/// What doesn't grow with how many texts are read
/// (`lodestar_sources::parse::WORKER_JUDGING_OWN`).
const OWN: usize = 2 * MIB;

/// Terms of the core's, and rules of yours that read a word anywhere, in a
/// file, near another, by its start and by its spelling.
fn engine(rules: bool) -> Engine {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    let mut e = Engine::new(Core::new(lists, CsList::default(), Switches::default()));
    if rules {
        let queries = [
            "absentword",
            "file:absentword",
            "\"absent phrase\"",
            "absentw*",
            "absentwrd~1",
            "absent NEAR/5 word",
            "movie -absentword",
            "ext:zzz",
        ];
        e.rules = rules_of(&queries).into();
    }
    e
}

/// `queries` as rules of yours that hide.
fn rules_of(queries: &[&str]) -> Vec<UserRule> {
    let rule = |(q, id): (&&str, u32)| UserRule {
        id,
        query: parse(q).unwrap(),
        action: Action::Hide,
        enabled: true,
        shadow_until: None,
        unless: None,
    };
    queries.iter().zip(1..).map(rule).collect()
}

fn judge(e: &Engine, name: &str, files: &[FileInfo]) -> impl Fn() -> Verdict + use<> {
    let class = classify(name, files);
    let (e, name, files) = (e.clone(), name.to_owned(), files.to_vec());
    move || {
        let facts = Facts {
            class: &class,
            size: 1,
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let item = Item {
            hashes: &[[7; 20]],
            name: &name,
            files: &files,
            content_type: class.content_type,
        };
        e.judge_classified(&item, Some(&facts), 0).0
    }
}

/// `judge` with `share`: its outcome, and the most it held at once.
fn held(share: usize, judge: &impl Fn() -> Verdict) -> (Judgment<Verdict>, usize) {
    // What the thread keeps from judgment to judgment isn't this one's.
    let before = ALLOC.current_usage();
    ALLOC.reset_peak_usage();
    let judged = within(share, judge);
    (judged, ALLOC.peak_usage() - before)
}

/// `files` paths in folders of `depth` segments, `of` of them distinct.
#[derive(Debug, Clone)]
struct Shape {
    files: usize,
    folders: usize,
    depth: usize,
    /// Words of a folder's segment, and of a file's own name.
    words: (usize, usize),
    /// What the words are made of.
    pieces: Vec<&'static str>,
    /// Every word is another.
    distinct: bool,
}

impl Shape {
    fn list(&self) -> Vec<FileInfo> {
        let mut n = 0usize;
        let mut text = |words: usize| {
            let mut t = String::new();
            for _ in 0..words {
                let piece = self.pieces[n % self.pieces.len()];
                n += 1;
                let next = if self.distinct {
                    format!("{piece}{n:x} ")
                } else {
                    format!("{piece} ")
                };
                if t.len() + next.len() > 4_000 / (self.depth + 1) {
                    break;
                }
                t += &next;
            }
            t
        };
        let folders: Vec<Vec<String>> = (0..self.folders)
            .map(|_| (0..self.depth).map(|_| text(self.words.0)).collect())
            .collect();
        (0..self.files)
            .map(|i| {
                let mut path = folders[i % folders.len()].clone();
                path.push(format!("{i} {}", text(self.words.1)));
                FileInfo::new(path, 1)
            })
            .collect()
    }
}

fn shape() -> impl Strategy<Value = Shape> {
    let piece = prop::sample::select(vec![
        "ab",
        "abc",
        "a",
        "1",
        "lexa",
        "rolea",
        "codex",
        "15",
        "yo",
        "l3xa",
        "a1b2c",
        "docu",
        "\u{fff0}ab",
        "\u{4e2d}\u{6587}",
        "\u{430}\u{431}x",
        "\u{24db}",
        "movie",
        "x264-grp",
    ]);
    (
        prop_oneof![1usize..50, 200..3_000usize],
        prop_oneof![Just(1usize), 2..200usize],
        1usize..12,
        (
            prop_oneof![1usize..8, 50..400usize],
            prop_oneof![0usize..6, 20..200usize],
        ),
        prop::collection::vec(piece, 1..6),
        any::<bool>(),
    )
        .prop_map(|(files, folders, depth, words, pieces, distinct)| Shape {
            files,
            folders,
            depth,
            words,
            pieces,
            distinct,
        })
}

/// Held by each test: the allocator counts every thread's.
static ALONE: std::sync::Mutex<()> = std::sync::Mutex::new(());

/// An engine with `queries` as rules of yours.
fn with_rules(queries: &[&str]) -> Engine {
    let mut e = engine(false);
    e.rules = rules_of(queries).into();
    e
}

/// `n` files with a long name each, the last one's with "lastword" in it.
fn long_names(n: usize) -> Vec<FileInfo> {
    let name = |i: usize| {
        let words: String = (0..300).map(|w| format!("some{} ", (i + w) % 50)).collect();
        let last = if i + 1 == n { "lastword" } else { "" };
        FileInfo::new(vec!["disc".into(), format!("{i} {words}{last}")], 1)
    };
    (0..n).map(name).collect()
}

/// A rule that reads the files' texts one by one stops wherever its share
/// ends, and keeps to it: whatever the share, it's the whole judgment or
/// none.
#[test]
fn a_rule_that_reads_each_file_keeps_to_its_share() {
    let _alone = ALONE.lock();
    let files = long_names(400);
    for query in [
        "file:(name:lastword)",
        "file:(path:lastword)",
        "file:lastword",
        "path:lastword",
    ] {
        let judge = judge(&with_rules(&[query]), "a movie of 2019", &files);
        let want = judge();
        assert!(want.decision.is_some(), "{query}");
        let _ = held(usize::MAX, &judge);
        let (judged, all) = held(usize::MAX, &judge);
        assert_eq!(judged, Judgment::Whole(want.clone()));
        let (mut whole, mut stopped) = (0, 0);
        for share in (0..=40).map(|n| n * all / 20) {
            let (judged, at_once) = held(share, &judge);
            assert!(at_once <= share + OWN, "{query}: {at_once} with {share}");
            match judged {
                Judgment::Whole(v) => {
                    assert_eq!(v, want, "{query}");
                    whole += 1;
                }
                Judgment::Stopped => stopped += 1,
            }
        }
        assert!(whole > 3 && stopped > 10, "{query}: {whole} {stopped}");
    }
}

/// After a judgment with a share the thread holds only its tables of a
/// fixed size, a part of [`OWN`]: the next one has all of its share.
#[test]
fn only_fixed_tables_are_held_after_a_judgment() {
    let _alone = ALONE.lock();
    let engine = engine(true);
    let small = [FileInfo::new(vec!["a.mkv".into()], 1)];
    let of = |files: &[FileInfo]| judge(&engine, "a movie \u{fff0}of 2019", files);
    let large: Vec<FileInfo> = (0..400)
        .map(|i| {
            let words: String = (0..300).map(|w| format!("w{:x} ", i * 300 + w)).collect();
            FileInfo::new(vec![format!("disc {i}"), words], 1)
        })
        .collect();
    let (large, small) = (of(&large), of(&small));
    // The thread's own tables, made once.
    let _ = held(usize::MAX, &small);
    let before = ALLOC.current_usage();
    let (judged, at_once) = held(usize::MAX, &large);
    let kept = ALLOC.current_usage().saturating_sub(before);
    assert!(matches!(judged, Judgment::Whole(_)) && at_once > 2 * OWN);
    drop(judged);
    assert!(kept < OWN / 2, "{kept} of {at_once} kept");
}

#[test]
fn a_judgment_keeps_to_its_share() {
    let _alone = ALONE.lock();
    let engines = [engine(false), engine(true)];
    let small = [FileInfo::new(vec!["a movie.mkv".into()], 1)];
    // What's kept for good, made before anything is measured.
    for e in &engines {
        let _ = held(usize::MAX, &judge(e, "a movie \u{fff0}\u{4e2d}", &small));
    }
    let seen = std::cell::Cell::new((0, 0, 0));
    let mut runner = proptest::test_runner::TestRunner::new(ProptestConfig::with_cases(400));
    let shares = prop::sample::select(vec![256 << 10, MIB, 4 * MIB, 8 * MIB, 20 * MIB]);
    runner
        .run(
            &(shape(), any::<bool>(), shares),
            |(shape, rules, share)| {
                let files = shape.list();
                let judge = judge(&engines[usize::from(rules)], "a movie of 2019", &files);
                let (judged, at_once) = held(share, &judge);
                prop_assert!(at_once <= share + OWN, "{at_once} held with {share}");
                let (whole, stopped, most) = seen.get();
                let most = most.max(at_once.saturating_sub(share));
                match judged {
                    Judgment::Whole(v) => {
                        seen.set((whole + 1, stopped, most));
                        prop_assert_eq!(v, judge());
                    }
                    Judgment::Stopped => seen.set((whole, stopped + 1, most)),
                }
                Ok(())
            },
        )
        .unwrap();
    let (whole, stopped, most) = seen.get();
    println!("{whole} judged, {stopped} stopped, {most} bytes past a share at most");
    assert!(whole > 20 && stopped > 20, "{whole} {stopped}");
}
