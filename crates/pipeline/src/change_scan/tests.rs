use super::*;
use std::collections::BTreeMap as Map;

use lodestar_bencode::{OwnedValue, to_vec};
use lodestar_store::{NewTorrent, SourceId, flags};
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

/// A multi-file torrent's info dictionary; `salt` makes its hash unique.
fn info(name: &str, files: &[(String, u64)], salt: u32) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(p, size)| {
            let mut d = std::collections::BTreeMap::new();
            d.insert(b"length".to_vec(), OwnedValue::Int(*size as i64));
            d.insert(
                b"path".to_vec(),
                OwnedValue::List(p.split('/').map(OwnedValue::from).collect()),
            );
            OwnedValue::Dict(d)
        })
        .collect();
    let mut d = std::collections::BTreeMap::new();
    d.insert(b"files".to_vec(), OwnedValue::List(files));
    d.insert(b"name".to_vec(), OwnedValue::from(name));
    d.insert(b"piece length".to_vec(), OwnedValue::Int(1 << 18));
    d.insert(
        b"pieces".to_vec(),
        OwnedValue::Bytes(salt.to_le_bytes().repeat(5)),
    );
    to_vec(&OwnedValue::Dict(d))
}

fn add(store: &mut Store, name: &str, files: &[(String, u64)], salt: u32) -> i64 {
    let raw = info(name, files, salt);
    let info = lodestar_metainfo::Info::parse(&raw).unwrap();
    store
        .insert(&[NewTorrent {
            info: &info,
            raw_info: Some(&raw),
            discovered_at: 1,
            metadata_at: 1,
            extra_flags: 0,
            source: SourceId::new(0).unwrap(),
        }])
        .unwrap()[0]
        .id()
}

fn memory() -> Store {
    let mut s = Store::open_in_memory(StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    s
}

fn on_disk() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let mut s = Store::open(dir.path().join("t.db"), StoreConfig::default()).unwrap();
    s.register_source("dht", "1", 1).unwrap();
    (dir, s)
}

/// The engine as the pipeline loads it from `store`.
fn loaded(store: &Store) -> Arc<Handle> {
    let h = crate::default_filter();
    let from = crate::StoreFilter::read(store).unwrap();
    crate::load_filter(&h, &from);
    Arc::new(h)
}

fn ctx(filter: &Handle) -> Backfill<'_> {
    Backfill {
        filter: Some(filter),
        sealer: None,
        quarantine_secs: 86_400,
        adult: AdultSources::default(),
    }
}

/// The re-judge of every stored torrent, to its end.
fn rejudge_all(store: &mut Store, filter: &Handle) {
    for _ in 0..10_000 {
        match crate::core_rejudge::rejudge_stored(store, filter, 256, &ctx(filter), &|_, _| {})
            .unwrap()
        {
            None => return,
            Some(b) if b.finished => return,
            Some(_) => {}
        }
    }
    panic!("the re-judge didn't end");
}

/// Today's filter on every torrent waiting, to the last.
fn judge_waiting(store: &mut Store, filter: &Handle) -> usize {
    let mut judged = 0;
    let mut after = 0;
    for _ in 0..10_000 {
        if store.list_pending_count().unwrap() == 0 {
            return judged;
        }
        match crate::core_rejudge::judge_pending(
            store,
            filter,
            after,
            256,
            &ctx(filter),
            None,
            &|_, _| {},
        )
        .unwrap()
        {
            None => return judged,
            Some(p) => {
                judged += p.judged;
                after = if p.wrapped { 0 } else { p.last };
            }
        }
    }
    panic!("the torrents waiting weren't all judged");
}

fn waiting(store: &Store, id: i64) -> bool {
    store
        .torrent_any(id)
        .unwrap()
        .is_some_and(|r| r.flags & flags::LIST_PENDING != 0)
}

/// A torrent's verdict: its filter marks while stored; once held, the
/// hold's kind and rule, and how long a quarantine lasts.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Verdict {
    Stored(i64),
    Tombstone(String),
    Quarantine(String, i64),
    Gone,
}

fn verdicts(store: &Store, ids: &[(i64, [u8; 20])]) -> Vec<Verdict> {
    use lodestar_store::rusqlite::OptionalExtension;
    const MARKS: i64 = flags::HIDDEN | flags::DEMOTED | flags::FLAGGED | flags::LIST_PENDING;
    let c = store.connection();
    ids.iter()
        .map(|(id, hash)| {
            if let Some(r) = store.torrent_any(*id).unwrap() {
                return Verdict::Stored(r.flags & MARKS);
            }
            let tomb: Option<String> = c
                .query_row(
                    "SELECT rule FROM tombstones WHERE hash = ?1",
                    [&hash[..]],
                    |r| r.get(0),
                )
                .optional()
                .unwrap();
            if let Some(rule) = tomb {
                return Verdict::Tombstone(rule);
            }
            let held: Option<(String, i64)> = c
                .query_row(
                    "SELECT rule, expires_at - at FROM quarantine WHERE hash = ?1",
                    [&hash[..]],
                    |r| Ok((r.get(0)?, r.get(1)?)),
                )
                .optional()
                .unwrap();
            match held {
                Some((rule, lasts)) => Verdict::Quarantine(rule, lasts),
                None => Verdict::Gone,
            }
        })
        .collect()
}

/// A judged library, covered under its engine: as a completed re-judge
/// leaves it.
fn judged_and_covered(store: &mut Store) {
    let filter = loaded(store);
    rejudge_all(store, &filter);
    let engine = filter.current();
    assert!(
        store
            .seed_pack_scan_covered(&target(&engine), engine.core_epoch)
            .unwrap(),
        "covered"
    );
}

// The pack prefilter's generator (`lodestar_filter::packs::prefilter`'s
// tests): the words, separators, extensions and sizes the rules and the
// classifier read, the files the rarer rules need, and names read from a
// folder.
const WORDS: &[&str] = &[
    "Lake",
    "Walk",
    "Film",
    "Album",
    "Editor",
    "2021",
    "1999",
    "1080p",
    "720p",
    "2160p",
    "480p",
    "x264",
    "HEVC",
    "WEB-DL",
    "BluRay",
    "HDTV",
    "DVDRip",
    "-GRP",
    "S01E02",
    "S01E03",
    "v2.1",
    "x64",
    "FLAC",
    "320kbps",
    "Artist",
    "codec",
    "player",
    "Setup",
    "INSTALL",
    "installer",
    "unlock",
    "survey",
    "human",
    "verification",
    "verify",
    "password",
    "click here",
    "how to open",
    "how to",
    "download",
    "from",
    "visit",
    "www",
    "spotify",
    "netflix",
    "robux",
    "vbucks",
    "paypal",
    "generator",
    "hack",
    "free",
    "premium",
    "unlocked",
    "activator",
    "Crack",
    "cracked",
    "keygen",
    "keymaker",
    "pre activated",
    "trainer",
    "mod",
    "offline",
    "sample",
    "trailer",
    "CAM",
    "HDCAM",
    "TS",
    "HD TS",
    "TC",
    "SCR",
    "DVDSCR",
    "telesync",
    "[site.com]",
    "(tracker.org)",
    "www.site.com",
];

const SEPS: &[&str] = &[".", " ", "_", "-", " - ", "[", "]"];

const EXTS: &[&str] = &[
    "mkv",
    "mp4",
    "ts",
    "avi",
    "vob",
    "ifo",
    "mp3",
    "flac",
    "rar",
    "r00",
    "001",
    "part1.rar",
    "zip",
    "7z",
    "exe",
    "scr",
    "pif",
    "bat",
    "lnk",
    "url",
    "txt",
    "nfo",
    "sfv",
    "html",
    "pdf",
    "iso",
    "jpg",
    "srt",
    "msi",
    "com",
    "js",
    "apk",
    "mp4.exe",
    "mp3 .scr",
    "pdf.exe",
    "cmd",
    "vbs",
    "hta",
    "ps1",
    "jar",
];

const SIZES: &[u64] = &[
    0,
    10,
    64 * 1024 - 1,
    64 * 1024,
    (40 << 20) - 1,
    40 << 20,
    700 << 20,
    4 << 30,
];

const DIRS: &[&str] = &["BDMV", "VIDEO_TS", "Sample", "Subs", "Film 2021"];

/// Files the rarer rules need.
const RARE: &[&[(&str, u64)]] = &[
    &[("Film.rar", 700 << 20), ("Password.txt", 64 * 1024 - 1)],
    &[("Pack.rar", 4 << 30), ("How to open.txt", 10)],
    &[("Pack.zip", 1 << 30), ("Unlock password.txt", 10)],
    &[("Film.mkv", 700 << 20), ("Codec Player Setup.exe", 10)],
    &[("Film.mkv", (40 << 20) - 1), ("Install.exe", 10)],
    &[("setup.exe", 50 << 20)],
    &[("Film.2021.1080p.BluRay.x264-GRP.mkv", 4 << 30)],
];

/// Names that make the rarer rules match.
const NAMES: &[&str] = &[
    "Film.2021.1080p.BluRay.x264-GRP",
    "Film.2021.HDCAM.x264",
    "Example Editor v2.1 x64 Crack",
    "Spotify Premium Free",
    "Robux Generator",
    "Film 2021 1080p",
    "www.site.com - Film",
];

#[derive(Debug, Clone)]
struct Torrent {
    name: String,
    files: Vec<(String, u64)>,
}

fn text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec(
        (prop::sample::select(WORDS), prop::sample::select(SEPS)),
        1..max,
    )
    .prop_map(|parts| parts.into_iter().map(|(w, s)| format!("{w}{s}")).collect())
}

fn file() -> impl Strategy<Value = (String, u64)> {
    (
        prop::option::weighted(0.2, prop::sample::select(DIRS)),
        text(4),
        prop::sample::select(EXTS),
        prop::sample::select(SIZES),
    )
        .prop_map(|(dir, stem, ext, size)| {
            let stem = stem.replace('/', " ");
            let name = format!("{stem}.{ext}");
            (dir.map_or(name.clone(), |d| format!("{d}/{name}")), size)
        })
}

fn torrent() -> impl Strategy<Value = Torrent> {
    (
        prop_oneof![
            3 => text(10),
            1 => prop::sample::select(NAMES).prop_map(str::to_owned),
        ],
        prop::bool::weighted(0.05),
        prop::collection::vec(file(), 1..5),
        prop::option::weighted(0.3, prop::sample::select(RARE)),
    )
        .prop_map(|(name, stuffed, mut files, rare)| {
            files.extend(
                rare.into_iter()
                    .flatten()
                    .map(|(p, s)| ((*p).to_owned(), *s)),
            );
            Torrent {
                // A name over 300 characters, its words repeated (SP-2).
                name: if stuffed {
                    name.repeat(300 / name.len().max(1) + 2)
                } else {
                    name
                },
                files,
            }
        })
}

/// A change that makes the packs hold more, and nothing less.
#[derive(Debug, Clone, Copy)]
enum Change {
    /// A pack switched on.
    Pack(&'static str),
    /// A pack switched on with its versions as they were.
    Versions(&'static str),
    /// A rule of a pack that's on, switched on again.
    Rule(PackRule),
    /// An override at drop, against the version applied.
    Drop(PackRule),
    /// An override at drop against another version: at least drop.
    AtLeast(PackRule),
}

impl Change {
    /// The rules the change makes hold more.
    fn rules(self) -> Vec<PackRule> {
        let of = |p: &str| -> Vec<PackRule> {
            PackRule::ALL
                .into_iter()
                .filter(|r| r.pack().as_str() == p && scannable(*r))
                .collect()
        };
        match self {
            Change::Pack(p) | Change::Versions(p) => of(p),
            Change::Rule(r) | Change::Drop(r) | Change::AtLeast(r) => vec![r],
        }
    }
}

/// The rules a scan can match: all but SP-3 and SP-4, which match only at
/// commit.
fn scannable(r: PackRule) -> bool {
    !matches!(r, PackRule::Sp3 | PackRule::Sp4)
}

const PACKS: &[&str] = &[
    "malware",
    "lures",
    "fakes",
    "spam",
    "scams",
    "unauthorised-copy",
];

fn scannable_rules() -> Vec<PackRule> {
    PackRule::ALL
        .into_iter()
        .filter(|r| scannable(*r))
        .collect()
}

fn change() -> impl Strategy<Value = Change> {
    let rule = || prop::sample::select(scannable_rules());
    prop_oneof![
        prop::sample::select(PACKS).prop_map(Change::Pack),
        prop::sample::select(PACKS).prop_map(Change::Versions),
        rule().prop_map(Change::Rule),
        rule().prop_map(Change::Drop),
        rule().prop_map(Change::AtLeast),
    ]
}

/// Every rule at the version this build ships, as the applied rows.
fn applied() -> String {
    lodestar_filter::packs::upgrade::current_record(
        &lodestar_filter::packs::manifest::Manifest::builtin(),
    )
    .encode()
}

/// MW-2 and FK-2 at version 1, the rest as this build ships them, as the
/// applied rows: an install that hasn't taken their narrowing.
fn older() -> String {
    at_version_1(&[PackRule::Mw2, PackRule::Fk2])
}

/// `rules` at version 1, the rest as this build ships them, as the applied
/// rows.
fn at_version_1(rules: &[PackRule]) -> String {
    let manifest = lodestar_filter::packs::manifest::Manifest::builtin();
    let mut record = lodestar_filter::packs::upgrade::current_record(&manifest);
    for &rule in rules {
        assert!(manifest.entry(rule).current().version > 1, "{}", rule.id());
        record.0.insert(rule.id().to_owned(), 1);
    }
    record.encode()
}

/// `rule`'s version in the applied rows `rows`.
fn version(rule: PackRule, rows: &str) -> u32 {
    lodestar_filter::packs::upgrade::Applied::decode(rows)
        .and_then(|a| a.get(rule))
        .expect("every rule is applied")
}

/// The store before `change`: `on` packs switched on, as the change needs
/// them, the rules at the versions of the applied rows `rows`, the corpus
/// stored. Returns each torrent's id and hash.
fn library(
    corpus: &[Torrent],
    on: &[&str],
    change: Change,
    rows: &str,
) -> (Store, Vec<(i64, [u8; 20])>) {
    let mut s = memory();
    s.write_pack_versions([Some(rows), Some(rows)], None)
        .unwrap();
    for p in PACKS {
        s.set_pack_switch(p, on.contains(p)).unwrap();
    }
    match change {
        Change::Pack(p) | Change::Versions(p) => s.set_pack_switch(p, false).unwrap(),
        Change::Rule(r) => {
            s.set_pack_switch(r.pack().as_str(), true).unwrap();
            s.set_pack_switch(r.id(), false).unwrap();
        }
        Change::Drop(r) | Change::AtLeast(r) => {
            s.set_pack_switch(r.pack().as_str(), true).unwrap();
        }
    }
    let ids = corpus
        .iter()
        .enumerate()
        .map(|(i, t)| {
            let id = add(&mut s, &t.name, &t.files, i as u32);
            (id, s.torrent_any(id).unwrap().unwrap().info_hash.0)
        })
        .collect();
    (s, ids)
}

/// `change`, on a store whose rules are at the versions of `rows`.
fn apply(store: &mut Store, change: Change, rows: &str) {
    match change {
        Change::Pack(p) => store.set_pack_switch(p, true).unwrap(),
        Change::Versions(p) => store
            .write_pack_versions([Some(rows), Some(rows)], Some((p, true)))
            .unwrap(),
        Change::Rule(r) => store.set_pack_switch(r.id(), true).unwrap(),
        Change::Drop(r) => store
            .set_pack_override_strengthening(
                r.id(),
                Some(&format!("1\n{}\ndrop", version(r, rows))),
            )
            .unwrap(),
        Change::AtLeast(r) => store
            .set_pack_override_strengthening(
                r.id(),
                Some(&format!("1\n{}\ndrop", version(r, rows) + 7)),
            )
            .unwrap(),
    }
}

/// `change` switched back.
fn undo(store: &mut Store, change: Change) {
    match change {
        Change::Pack(p) | Change::Versions(p) => store.set_pack_switch(p, false).unwrap(),
        Change::Rule(r) => store.set_pack_switch(r.id(), false).unwrap(),
        Change::Drop(r) | Change::AtLeast(r) => store.set_pack_override(r.id(), None).unwrap(),
    }
}

/// The equivalence for one corpus and change: the scan and the judgment
/// of what it put aside leave every torrent as the re-judge of every
/// stored torrent does. Returns how many torrents each of the change's
/// rules matches.
fn equivalent(
    corpus: &[Torrent],
    on: &[&str],
    change: Change,
    rows: &str,
) -> Result<Vec<(PackRule, usize)>, String> {
    // By the re-judge of every stored torrent: nothing covered.
    let (mut full, ids) = library(corpus, on, change, rows);
    let f = loaded(&full);
    rejudge_all(&mut full, &f);
    apply(&mut full, change, rows);
    if full.pack_scan_covered().unwrap().is_some() {
        return Err("covered with no scan".into());
    }
    let f = loaded(&full);
    rejudge_all(&mut full, &f);
    // By the scan: covered, so the change puts no re-judge due.
    let (mut scanned, same) = library(corpus, on, change, rows);
    assert_eq!(ids, same);
    judged_and_covered(&mut scanned);
    apply(&mut scanned, change, rows);
    let filter = loaded(&scanned);
    let engine = filter.current();
    if scanned
        .core_rejudge_due(lodestar_filter::CORE_VERSION)
        .unwrap()
        .is_some()
    {
        return Err("a strengthening change put the re-judge due".into());
    }
    look(&mut scanned, &engine, false).unwrap();
    scan_to_end(&mut scanned, &engine, &ctx(&filter)).unwrap();
    judge_waiting(&mut scanned, &filter);
    let (a, b) = (verdicts(&full, &ids), verdicts(&scanned, &ids));
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        if x != y {
            return Err(format!(
                "{:?}: by the re-judge {x:?}, by the scan {y:?}",
                corpus[i]
            ));
        }
    }
    // How many torrents each rule of the change matches: the reach.
    let reach = change
        .rules()
        .into_iter()
        .map(|r| {
            let n = corpus
                .iter()
                .filter(|t| {
                    let files: Vec<lodestar_classify::FileInfo> = t
                        .files
                        .iter()
                        .map(|(p, s)| {
                            lodestar_classify::FileInfo::new(
                                p.split('/').map(str::to_owned).collect(),
                                *s,
                            )
                        })
                        .collect();
                    let other = Other::of(&t.name, &files, None);
                    scan_matches(&engine, &t.name, &files, &other, false, &[r])
                })
                .count();
            (r, n)
        })
        .collect();
    Ok(reach)
}

fn library_strategy() -> impl Strategy<Value = (Vec<Torrent>, Vec<&'static str>, Change)> {
    (
        prop::collection::vec(torrent(), 200),
        prop::sample::subsequence(PACKS, 0..4),
        change(),
    )
}

fn equivalence_cases() -> u32 {
    std::env::var("CHANGE_SCAN_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(64)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(equivalence_cases()))]

    /// A change that makes the packs hold more, handled by the scan and
    /// the judgment of what it put aside, leaves every torrent's verdict
    /// exactly as the re-judge of every stored torrent leaves it.
    #[test]
    fn the_scan_judges_as_the_re_judge((corpus, on, change) in library_strategy()) {
        if let Err(e) = equivalent(&corpus, &on, change, &applied()) {
            prop_assert!(false, "{:?}: {}", change, e);
        }
    }
}

/// The rules with an earlier version this build keeps.
const OLDER: [PackRule; 2] = [PackRule::Mw2, PackRule::Fk2];

const MB: u64 = 1 << 20;

/// A music-production pack near MW-2@2's guard: samples in sample folders
/// or not, presets, and an installer of one kind or another.
fn sample_pack() -> impl Strategy<Value = Torrent> {
    (
        prop::collection::vec(
            prop::sample::select(vec!["Kicks/", "Snares/", "Samples/", ""]),
            1..4,
        ),
        0..3usize,
        prop::sample::select(vec!["setup.exe", "setup.msi", "setup.bat"]),
    )
        .prop_map(|(folders, presets, installer)| {
            let mut files: Vec<(String, u64)> = folders
                .iter()
                .enumerate()
                .map(|(i, d)| (format!("{d}Sound {i:02}.wav"), 30 * MB))
                .collect();
            files.extend((0..presets).map(|i| (format!("Preset {i}.fxp"), 40_000)));
            files.push((installer.to_owned(), 2 * MB));
            Torrent {
                name: "Example Pack WAV".to_owned(),
                files,
            }
        })
}

/// A season of short episodes near FK-2@2's guard: the episodes' sizes
/// about its floor and spread, under a name of the series or not.
fn short_episodes() -> impl Strategy<Value = Torrent> {
    (
        prop::sample::select(vec![
            "Example Shorts S01 1080p WEB",
            "Example.Shorts.S01.1080p",
        ]),
        prop::collection::vec(
            prop::sample::select(vec![16 * MB - 1, 16 * MB, 17 * MB, 30 * MB, 34 * MB + 1]),
            1..4,
        ),
    )
        .prop_map(|(name, sizes)| Torrent {
            name: name.to_owned(),
            files: sizes
                .into_iter()
                .enumerate()
                .map(|(i, size)| {
                    (
                        format!("Example Shorts S01E{:02} 1080p WEB.mkv", i + 1),
                        size,
                    )
                })
                .collect(),
        })
}

/// The general torrents, and ones near the guards MW-2 and FK-2 took after
/// version 1.
fn older_torrent() -> impl Strategy<Value = Torrent> {
    prop_oneof![
        3 => torrent(),
        1 => sample_pack(),
        1 => short_episodes(),
    ]
}

/// A change that makes MW-2 or FK-2 hold more.
fn older_change() -> impl Strategy<Value = Change> {
    let pack = || prop::sample::select(vec!["malware", "fakes"]);
    let rule = || prop::sample::select(OLDER.to_vec());
    prop_oneof![
        pack().prop_map(Change::Pack),
        pack().prop_map(Change::Versions),
        rule().prop_map(Change::Rule),
        rule().prop_map(Change::Drop),
        rule().prop_map(Change::AtLeast),
    ]
}

/// What the scan put aside under `change`, switched back before today's
/// filter judged it, is released: switching back holds less, which puts
/// the re-judge of every stored torrent due, and that leaves every
/// torrent's verdict as before the change.
fn released(corpus: &[Torrent], on: &[&str], change: Change, rows: &str) -> Result<(), String> {
    let (mut before, ids) = library(corpus, on, change, rows);
    judged_and_covered(&mut before);
    let (mut s, same) = library(corpus, on, change, rows);
    assert_eq!(ids, same);
    judged_and_covered(&mut s);
    apply(&mut s, change, rows);
    let engine = loaded(&s).current();
    look(&mut s, &engine, false).unwrap();
    let filter = loaded(&s);
    scan_to_end(&mut s, &engine, &ctx(&filter)).unwrap();
    undo(&mut s, change);
    if s.core_rejudge_due(lodestar_filter::CORE_VERSION)
        .unwrap()
        .is_none()
    {
        return Err("switching back put no re-judge due".into());
    }
    let filter = loaded(&s);
    rejudge_all(&mut s, &filter);
    judge_waiting(&mut s, &filter);
    let (a, b) = (verdicts(&before, &ids), verdicts(&s, &ids));
    for (i, (x, y)) in a.iter().zip(&b).enumerate() {
        if x != y {
            return Err(format!(
                "{:?}: before the change {x:?}, switched back {y:?}",
                corpus[i]
            ));
        }
    }
    Ok(())
}

fn older_cases() -> u32 {
    (equivalence_cases() / 4).max(1)
}

/// The engine on a store with `malware` and `fakes` on, its rules at the
/// versions of `rows`.
fn engine_at(rows: &str) -> Arc<Engine> {
    let (s, _) = library(&[], &["malware", "fakes"], Change::Pack("spam"), rows);
    loaded(&s).current()
}

/// The verdicts of `corpus` judged with `malware` and `fakes` on, the
/// rules at the versions of `rows`.
fn judged_at(corpus: &[Torrent], rows: &str) -> Vec<Verdict> {
    let (mut s, ids) = library(corpus, &["malware", "fakes"], Change::Pack("spam"), rows);
    let filter = loaded(&s);
    rejudge_all(&mut s, &filter);
    verdicts(&s, &ids)
}

/// The generated libraries reach what MW-2 and FK-2 hold only at version
/// 1: over corpora from a fixed seed, each rule alone at version 1 leaves
/// some torrents' verdicts other than at the version this build ships. So
/// the test below tells the older versions from the newer.
#[test]
fn the_generator_reaches_what_only_version_1_holds() {
    let mut runner = TestRunner::deterministic();
    let corpora = prop::collection::vec(older_torrent(), 200);
    let new = applied();
    let mut reach: Map<PackRule, usize> = Map::new();
    for _ in 0..4 {
        let corpus = corpora.new_tree(&mut runner).unwrap().current();
        let b = judged_at(&corpus, &new);
        for rule in OLDER {
            let a = judged_at(&corpus, &at_version_1(&[rule]));
            *reach.entry(rule).or_default() += a.iter().zip(&b).filter(|(x, y)| x != y).count();
        }
    }
    for rule in OLDER {
        let n = reach.get(&rule).copied().unwrap_or(0);
        assert!(n >= MIN_REACH, "{} at version 1 alone held {n}", rule.id());
    }
}

/// The engine applies the older versions the rows hold.
#[test]
fn the_older_rows_apply_the_older_versions() {
    let engine = engine_at(&older());
    for rule in OLDER {
        assert_eq!(engine.pack_versions.state(rule).apply, [1], "{}", rule.id());
    }
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(older_cases()))]

    /// With MW-2 and FK-2 at version 1: a change that makes them hold
    /// more, handled by the scan, holds what the re-judge at that version
    /// holds, and switched back it releases what it put aside.
    #[test]
    fn the_scan_judges_as_the_re_judge_at_older_versions(
        (corpus, on, change) in (
            prop::collection::vec(older_torrent(), 200),
            prop::sample::subsequence(PACKS, 0..4),
            older_change(),
        )
    ) {
        let rows = older();
        if let Err(e) = equivalent(&corpus, &on, change, &rows) {
            prop_assert!(false, "{:?}: {}", change, e);
        }
        if let Err(e) = released(&corpus, &on, change, &rows) {
            prop_assert!(false, "{:?}: {}", change, e);
        }
    }
}

/// The reach test's cases, from a fixed seed, one change per rule a scan
/// can match in turn.
const REACH_CASES: usize = 63;

/// Each rule a scan can match matches at least this many torrents over
/// the reach test's cases.
const MIN_REACH: usize = 3;

/// The generated libraries reach every rule a scan can match, so the
/// equivalence above tests each one.
#[test]
fn the_generator_reaches_every_rule() {
    let mut runner = TestRunner::deterministic();
    let corpora = (
        prop::collection::vec(torrent(), 200),
        prop::sample::subsequence(PACKS, 0..4),
    );
    let rules = scannable_rules();
    let mut reach: Map<PackRule, usize> = Map::new();
    for i in 0..REACH_CASES {
        let (corpus, on) = corpora.new_tree(&mut runner).unwrap().current();
        let r = rules[i % rules.len()];
        let change = match i / rules.len() % 3 {
            0 => Change::Rule(r),
            1 => Change::Drop(r),
            _ => Change::AtLeast(r),
        };
        for (rule, n) in equivalent(&corpus, &on, change, &applied())
            .unwrap_or_else(|e| panic!("{change:?}: {e}"))
        {
            *reach.entry(rule).or_default() += n;
        }
    }
    for r in rules {
        let n = reach.get(&r).copied().unwrap_or(0);
        assert!(n >= MIN_REACH, "{} matched {n} torrents", r.id());
    }
}

/// More cases: `CHANGE_SCAN_CASES=2000 cargo test -p lodestar-pipeline
/// --lib change_scan -- --ignored`.
#[test]
#[ignore = "long: run with CHANGE_SCAN_CASES"]
fn the_scan_judges_as_the_re_judge_at_length() {
    let mut runner = TestRunner::deterministic();
    let strategy = library_strategy();
    for _ in 0..equivalence_cases() {
        let (corpus, on, change) = strategy.new_tree(&mut runner).unwrap().current();
        equivalent(&corpus, &on, change, &applied()).unwrap_or_else(|e| panic!("{change:?}: {e}"));
    }
}

/// Every rule's part of the scan is needed: with one rule left out of the
/// check, the equivalence fails for a change of that rule. Prints each
/// rule's result: `cargo test -p lodestar-pipeline --lib change_scan
/// -- --ignored --nocapture every_rule_is_needed`. The change is the rule
/// switched on again, which holds what it matches whatever its action.
#[test]
#[ignore = "long: a mutation run per rule"]
fn every_rule_is_needed() {
    let corpora = (
        prop::collection::vec(torrent(), 200),
        prop::sample::subsequence(PACKS, 0..4),
    );
    let mut missed = Vec::new();
    for r in scannable_rules() {
        let mut runner = TestRunner::deterministic();
        test_hooks::SKIP_RULE.with(|s| s.set(Some(r)));
        let caught = (0..32).find(|_| {
            let (corpus, on) = corpora.new_tree(&mut runner).unwrap().current();
            equivalent(&corpus, &on, Change::Rule(r), &applied()).is_err()
        });
        test_hooks::SKIP_RULE.with(|s| s.set(None));
        println!(
            "{}: {}",
            r.id(),
            caught.map_or("not caught".into(), |n| format!("caught at case {}", n + 1))
        );
        if caught.is_none() {
            missed.push(r.id());
        }
    }
    assert!(missed.is_empty(), "not caught: {missed:?}");
}

/// The torrents of the end-to-end tests: one of each kind a malware rule
/// holds, and many that no malware rule can hold.
fn malware_library(store: &mut Store) -> (Vec<i64>, Vec<i64>) {
    let f = |files: &[(&str, u64)]| -> Vec<(String, u64)> {
        files.iter().map(|(p, s)| ((*p).to_owned(), *s)).collect()
    };
    let mut held = Vec::new();
    let mut plain = Vec::new();
    for i in 0..300u32 {
        let id = match i % 50 {
            0 => {
                let id = add(
                    store,
                    &format!("Film.{i}.2021.1080p"),
                    &f(&[("film.mp4.exe", 900)]),
                    i,
                );
                held.push(id);
                id
            }
            1 => {
                let id = add(
                    store,
                    &format!("Album {i}"),
                    &f(&[("a.mp3", 9 << 20), ("x.scr", 1)]),
                    i,
                );
                held.push(id);
                id
            }
            _ => {
                let id = add(
                    store,
                    &format!("Walk.{i}.2021.1080p.WEB-DL"),
                    &f(&[("walk.mkv", 900 << 20)]),
                    i,
                );
                plain.push(id);
                id
            }
        };
        let _ = id;
    }
    (held, plain)
}

/// Turns the writer's side until the scan under way ends, with a deadline.
fn run(scan: &mut ChangeScan, store: &mut Store, filter: &Arc<Handle>, setup: &Setup) -> Turn {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        let turn = scan
            .turn(store, &filter.current(), false, Some(setup))
            .unwrap();
        if turn.finished
            || turn.stopped
            || (!scan.scanning() && store.pack_scan().unwrap().is_none())
        {
            return turn;
        }
        assert!(Instant::now() < deadline, "the scan didn't end");
        std::thread::yield_now();
    }
}

/// Turns the writer's side until the scan under way has read past `from`,
/// with a deadline. Its readers must be held short of the scan's end.
fn until_through(
    scan: &mut ChangeScan,
    store: &mut Store,
    filter: &Arc<Handle>,
    setup: &Setup,
    from: i64,
) -> PackScan {
    let deadline = Instant::now() + Duration::from_secs(30);
    loop {
        scan.turn(store, &filter.current(), false, Some(setup))
            .unwrap();
        let s = store.pack_scan().unwrap().expect("a scan under way");
        if s.through > from {
            return s;
        }
        assert!(Instant::now() < deadline, "no progress past {from}: {s:?}");
        std::thread::yield_now();
    }
}

/// Holds readers at a chunk they claimed, before any of it is read
/// ([`Setup::fail_chunk`]), until released.
struct Hold {
    /// Chunks let through before it holds.
    after: usize,
    /// Chunks claimed, and whether it's released.
    state: Mutex<(usize, bool)>,
    changed: Condvar,
}

impl Hold {
    fn after(after: usize) -> Arc<Hold> {
        Arc::new(Hold {
            after,
            state: Mutex::new((0, false)),
            changed: Condvar::new(),
        })
    }

    fn hook(self: &Arc<Self>) -> TestHook {
        let hold = self.clone();
        Arc::new(move || {
            let mut st = hold.state.lock().unwrap();
            st.0 += 1;
            hold.changed.notify_all();
            if st.0 > hold.after {
                // Past any test's own deadline, so a test fails before a
                // held reader goes on by itself.
                let deadline = Duration::from_secs(90);
                drop(
                    hold.changed
                        .wait_timeout_while(st, deadline, |st| !st.1)
                        .unwrap(),
                );
            }
            false
        })
    }

    fn claimed(&self) -> usize {
        self.state.lock().unwrap().0
    }

    /// Waits until `n` chunks are claimed, with a deadline.
    fn until_claimed(&self, n: usize) {
        let deadline = Duration::from_secs(30);
        let st = self.state.lock().unwrap();
        let (st, _) = self
            .changed
            .wait_timeout_while(st, deadline, |st| st.0 < n)
            .unwrap();
        assert!(st.0 >= n, "{} of {n} chunks claimed", st.0);
    }

    fn release(&self) {
        self.state.lock().unwrap().1 = true;
        self.changed.notify_all();
    }
}

fn setup(dir: &tempfile::TempDir, filter: &Arc<Handle>) -> Setup {
    Setup {
        readers: 2,
        chunk: 16,
        ..Setup::new(
            dir.path().join("t.db"),
            StoreConfig::default(),
            filter.clone(),
        )
    }
}

#[test]
fn every_match_is_put_aside_and_judged_and_nothing_else_is() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_none()
    );
    let filter = loaded(&store);
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup(&dir, &filter));
    assert!(turn.finished);
    scan.stop();
    // Every torrent a malware rule holds waits; no other does.
    assert!(held.iter().all(|id| waiting(&store, *id)));
    assert!(plain.iter().all(|id| !waiting(&store, *id)));
    // Judged by today's filter: what malware holds is gone, and only the
    // torrents put aside were judged.
    let judged = judge_waiting(&mut store, &filter);
    assert_eq!(judged, held.len());
    assert!(held.iter().all(|id| {
        store
            .torrent_any(*id)
            .unwrap()
            .is_none_or(|r| r.flags & flags::HIDDEN != 0 && r.flags & flags::LIST_PENDING == 0)
    }));
    assert!(plain.iter().all(|id| store.torrent(*id).unwrap().is_some()));
    // What's covered is the engine's state.
    assert_eq!(
        store.pack_scan_covered().unwrap(),
        Some(target(&filter.current()))
    );
}

#[test]
fn a_second_change_mid_scan_starts_it_again() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    store.set_pack_switch("lures", false).unwrap();
    let (held, _) = malware_library(&mut store);
    let f = |p: &str, s: u64| vec![(p.to_owned(), s)];
    let lure = add(&mut store, "Film 2021 1080p", &f("site.url", 1), 9_000);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let first = look(&mut store, &filter.current(), false).unwrap().unwrap();
    // Part way through.
    store
        .pack_scan_progress(first.generation, &[], &[], held[2])
        .unwrap();
    store.set_pack_switch("lures", true).unwrap();
    let filter = loaded(&store);
    let second = look(&mut store, &filter.current(), false).unwrap().unwrap();
    assert_eq!(second.generation, first.generation + 1);
    assert_eq!(second.through, 0);
    assert_eq!(rules(second.rules).len(), rules(first.rules).len() + 4);
    assert!(scan_to_end(&mut store, &filter.current(), &ctx(&filter)).unwrap());
    assert!(held.iter().all(|id| waiting(&store, *id)));
    assert!(waiting(&store, lure));
}

#[test]
fn a_reader_that_fails_puts_its_chunks_aside_and_the_re_judge_stands_for_the_scan() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        readers: 1,
        fail_chunk: Some(Arc::new(|| true)),
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup);
    assert!(turn.stopped);
    scan.stop();
    // A failed chunk is put aside whole.
    let first = held.iter().chain(&plain).copied().min().unwrap();
    assert!(waiting(&store, first));
    // Stopped: the re-judge of every stored torrent is due.
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    assert_eq!(store.pack_scan().unwrap(), None);
}

#[test]
fn readers_that_wont_open_stop_the_scan() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        no_open: true,
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup);
    assert!(turn.stopped);
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
}

/// Readers that won't open and are gone before they're counted stop the
/// scan in its first turn, not at [`OPEN_DEADLINE`]: one that ended is
/// never counted back in.
#[test]
fn readers_gone_before_the_count_stop_the_scan_at_once() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        no_open: true,
        count_after_exit: true,
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = scan
        .turn(&mut store, &filter.current(), false, Some(&setup))
        .unwrap();
    assert!(turn.stopped, "the first turn finds the readers gone");
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
}

#[test]
fn a_check_that_panics_counts_as_a_match() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    let (_, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    look(&mut store, &filter.current(), false).unwrap();
    test_hooks::PANIC_ON.with(|p| p.set(Some(plain[7])));
    scan_to_end(&mut store, &filter.current(), &ctx(&filter)).unwrap();
    test_hooks::PANIC_ON.with(|p| p.set(None));
    assert!(waiting(&store, plain[7]));
    assert!(!waiting(&store, plain[8]));
}

#[test]
fn a_scan_goes_on_after_a_stop_and_starts_again_for_a_change_made_while_down() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let ids = {
        let mut ids: Vec<i64> = held.iter().chain(&plain).copied().collect();
        ids.sort_unstable();
        ids
    };
    // The reader is held at a chunk each time, so the scan can't end within
    // a turn, however long the writer's thread is kept waiting in it.
    let held_after = |filter: &Arc<Handle>, chunks: usize| {
        let hold = Hold::after(chunks);
        let setup = Setup {
            readers: 1,
            chunk: 8,
            fail_chunk: Some(hold.hook()),
            ..setup(&dir, filter)
        };
        (hold, setup)
    };
    // Read one chunk, then stop.
    let (hold, one_chunk) = held_after(&filter, 1);
    let mut scan = ChangeScan::new();
    let first = until_through(&mut scan, &mut store, &filter, &one_chunk, 0);
    assert_eq!(first.through, ids[7], "the first chunk");
    // What the reader posts from here on is never written: no turn follows.
    hold.release();
    scan.stop();
    drop(scan);
    let stopped_at = store.pack_scan().unwrap().unwrap();
    assert_eq!(stopped_at, first);
    assert!(stopped_at.through < stopped_at.top);
    // Started again: on from where it stood, the same generation.
    let (hold, one_chunk) = held_after(&filter, 1);
    let mut again = ChangeScan::new();
    let resumed = until_through(
        &mut again,
        &mut store,
        &filter,
        &one_chunk,
        stopped_at.through,
    );
    assert_eq!(resumed.generation, first.generation);
    assert_eq!(resumed.through, ids[15], "the chunk after the first");
    hold.release();
    again.stop();
    // A change while down: the next start finds the state differs from the
    // scan's and starts again from the first torrent.
    let base = version(PackRule::Mw1, &applied());
    store
        .set_pack_override_strengthening("MW-1", Some(&format!("1\n{base}\ndrop")))
        .unwrap();
    let filter = loaded(&store);
    let (hold, no_chunk) = held_after(&filter, 0);
    let mut third = ChangeScan::new();
    third
        .turn(&mut store, &filter.current(), false, Some(&no_chunk))
        .unwrap();
    let restarted = store.pack_scan().unwrap().unwrap();
    assert_eq!(restarted.generation, first.generation + 1);
    assert_eq!(restarted.through, 0);
    hold.release();
    let turn = run(&mut third, &mut store, &filter, &no_chunk);
    assert!(turn.finished);
    third.stop();
    assert!(held.iter().all(|id| waiting(&store, *id)));
}

#[test]
fn the_core_goes_first_and_the_scan_holds_no_read_while_it_waits() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let hold = Hold::after(0);
    let setup = Setup {
        readers: 2,
        chunk: 4,
        fail_chunk: Some(hold.hook()),
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    scan.turn(&mut store, &filter.current(), false, Some(&setup))
        .unwrap();
    // A pass put due while each reader has a chunk in flight.
    hold.until_claimed(2);
    scan.permit.set_core(true);
    store.set_pack_override("MW-1", Some("1\n1\nflag")).unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    hold.release();
    let deadline = Instant::now() + Duration::from_secs(30);
    while scan.readers.as_ref().unwrap().shared.lock().posted.len() < 2 {
        assert!(Instant::now() < deadline, "the readers finish their chunks");
        std::thread::yield_now();
    }
    // The readers finished what they held and wait with no read open: a
    // checkpoint that needs every reader out of the WAL completes.
    let deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let busy: i64 = store
            .connection()
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .unwrap();
        if busy == 0 {
            break;
        }
        assert!(Instant::now() < deadline, "a reader held a read");
        std::thread::yield_now();
    }
    // The core's pass runs meanwhile, to its end, with the readers waiting.
    let f = loaded(&store);
    rejudge_all(&mut store, &f);
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_none()
    );
    assert_eq!(hold.claimed(), 2, "nothing claimed while the core runs");
    // The pass took the scan away: its next turn records nothing and stops
    // following it.
    scan.permit.set_core(false);
    scan.turn(&mut store, &filter.current(), true, Some(&setup))
        .unwrap();
    scan.stop();
    assert_eq!(store.pack_scan().unwrap(), None);
}

#[test]
fn a_mixed_change_takes_the_re_judge_of_every_stored_torrent() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    // A pack switched on with versions that change: the re-judge, no scan.
    store
        .write_pack_versions([Some("MW-1@1"), Some("MW-1@1")], Some(("malware", true)))
        .unwrap();
    assert!(
        store
            .core_rejudge_due(lodestar_filter::CORE_VERSION)
            .unwrap()
            .is_some()
    );
    let filter = loaded(&store);
    assert_eq!(look(&mut store, &filter.current(), true).unwrap(), None);
    assert_eq!(store.pack_scan_covered().unwrap(), None);
}

#[test]
fn the_permit_waits_for_the_core_and_lets_a_stop_through() {
    let permit = Arc::new(HeavyPermit::default());
    let stop = Arc::new(AtomicBool::new(false));
    permit.set_core(true);
    let (p, s) = (permit.clone(), stop.clone());
    let waiter = std::thread::spawn(move || p.wait_free(&s));
    stop.store(true, Ordering::Release);
    assert!(!waiter.join().unwrap());
    stop.store(false, Ordering::Release);
    let (p, s) = (permit.clone(), stop.clone());
    let waiter = std::thread::spawn(move || p.wait_free(&s));
    permit.set_core(false);
    assert!(waiter.join().unwrap());
    let _ = Map::<i64, i64>::new();
}

/// The scan records only how far it has read without a gap: a chunk read
/// ahead of one not back yet waits for it.
#[test]
fn progress_never_passes_a_chunk_not_back() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    let (held, _) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let mut scan = ChangeScan::new();
    scan.inline = false;
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    let s = store.pack_scan().unwrap().unwrap();
    let chunk = |from: i64, to: i64, hits: Vec<i64>| Posted {
        generation: s.generation,
        from,
        to,
        hits,
        failed: false,
    };
    // The second and third chunks are back; the first isn't.
    scan.absorb(
        vec![chunk(16, 32, vec![held[1]]), chunk(32, 48, vec![])],
        s.generation,
    );
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    let progress = store.pack_scan().unwrap().unwrap();
    assert_eq!(progress.through, 0, "a chunk not back yet");
    // What they found is put aside all the same.
    assert!(waiting(&store, held[1]));
    scan.absorb(vec![chunk(0, 16, vec![held[0]])], s.generation);
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    assert_eq!(store.pack_scan().unwrap().unwrap().through, 48);
    assert!(waiting(&store, held[0]));
    // A chunk of another generation is dropped.
    scan.absorb(
        vec![Posted {
            generation: s.generation + 1,
            from: 48,
            to: s.top,
            hits: vec![],
            failed: false,
        }],
        s.generation,
    );
    scan.turn(&mut store, &filter.current(), false, None)
        .unwrap();
    assert_eq!(store.pack_scan().unwrap().unwrap().through, 48);
}

/// Fails the first `n` times it's asked after `after` times it isn't.
fn fails(after: usize, n: usize) -> TestHook {
    let asked = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    Arc::new(move || {
        let i = asked.fetch_add(1, Ordering::AcqRel);
        i >= after && i < after.saturating_add(n)
    })
}

/// A listing that fails between claims claims nothing: the scan lists
/// again and every match is put aside; listings that keep failing stop it.
#[test]
fn a_listing_that_fails_claims_nothing() {
    for (n, finishes) in [(1, true), (usize::MAX / 2, false)] {
        let (dir, mut store) = on_disk();
        store.set_pack_switch("malware", false).unwrap();
        let (held, _) = malware_library(&mut store);
        judged_and_covered(&mut store);
        store.set_pack_switch("malware", true).unwrap();
        let filter = loaded(&store);
        let setup = Setup {
            readers: 1,
            fail_listing: Some(fails(1, n)),
            ..setup(&dir, &filter)
        };
        let mut scan = ChangeScan::new();
        let turn = run(&mut scan, &mut store, &filter, &setup);
        scan.stop();
        if finishes {
            assert!(turn.finished);
            assert!(held.iter().all(|id| waiting(&store, *id)));
        } else {
            assert!(turn.stopped);
            assert!(
                store
                    .core_rejudge_due(lodestar_filter::CORE_VERSION)
                    .unwrap()
                    .is_some()
            );
        }
    }
}

/// A chunk that fails to read between claims is put aside whole, and the
/// scan goes on to its end.
#[test]
fn a_chunk_that_fails_once_is_put_aside_and_the_scan_goes_on() {
    let (dir, mut store) = on_disk();
    store.set_pack_switch("malware", false).unwrap();
    let (held, plain) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let setup = Setup {
        readers: 1,
        fail_chunk: Some(fails(1, 1)),
        ..setup(&dir, &filter)
    };
    let mut scan = ChangeScan::new();
    let turn = run(&mut scan, &mut store, &filter, &setup);
    scan.stop();
    assert!(turn.finished);
    assert!(held.iter().all(|id| waiting(&store, *id)));
    // The second chunk, put aside whole; the rest only where it matches.
    let mut all: Vec<i64> = held.iter().chain(&plain).copied().collect();
    all.sort_unstable();
    assert!(all[16..32].iter().all(|id| waiting(&store, *id)));
    assert!(
        plain
            .iter()
            .filter(|id| !all[16..32].contains(id))
            .all(|id| !waiting(&store, *id))
    );
}

/// A look that fails is looked at again at the next turn.
#[test]
fn a_look_that_fails_is_tried_again() {
    let mut store = memory();
    store.set_pack_switch("malware", false).unwrap();
    let (held, _) = malware_library(&mut store);
    judged_and_covered(&mut store);
    store.set_pack_switch("malware", true).unwrap();
    let filter = loaded(&store);
    let mut scan = ChangeScan::new();
    scan.fail_look = 1;
    assert!(
        scan.turn(&mut store, &filter.current(), false, None)
            .is_err()
    );
    assert_eq!(store.pack_scan().unwrap(), None);
    let covered = Some(target(&filter.current()));
    for _ in 0..100 {
        scan.turn(&mut store, &filter.current(), false, None)
            .unwrap();
        if store.pack_scan_covered().unwrap() == covered {
            break;
        }
    }
    assert_eq!(store.pack_scan_covered().unwrap(), covered);
    assert!(held.iter().all(|id| waiting(&store, *id)));
}

/// A turn that panics as it writes loses nothing of the scan: it starts
/// over from the store's place and reaches its end. One that panics each
/// time stops the scan, and the re-judge of every stored torrent stands for
/// it.
#[test]
fn a_turn_that_panics_starts_the_scan_over() {
    for (times, finishes) in [(1, true), (1_000, false)] {
        let (dir, mut store) = on_disk();
        let (path, _) = store.reopen_args().unwrap();
        store.set_pack_switch("malware", false).unwrap();
        let (held, _) = malware_library(&mut store);
        judged_and_covered(&mut store);
        store.set_pack_switch("malware", true).unwrap();
        let filter = loaded(&store);
        let setup = Setup {
            readers: 1,
            ..setup(&dir, &filter)
        };
        crate::caught::tests::crash_on(&path, "scan_progress", times);
        let mut scan = ChangeScan::new();
        let deadline = Instant::now() + Duration::from_secs(30);
        let turn = loop {
            assert!(Instant::now() < deadline, "the scan never ended");
            let turn = crate::caught::step(&mut store, "change_scan", |store| {
                scan.turn(store, &filter.current(), false, Some(&setup))
            });
            match turn {
                Ok(t) if t.finished || t.stopped => break t,
                Ok(_) => std::thread::yield_now(),
                Err(Error::Panicked) => scan.start_over(),
                Err(e) => panic!("{e}"),
            }
        };
        scan.stop();
        assert_eq!((turn.finished, turn.stopped), (finishes, !finishes));
        if finishes {
            assert!(held.iter().all(|id| waiting(&store, *id)));
        } else {
            let due = store.core_rejudge_due(lodestar_filter::CORE_VERSION);
            assert!(due.unwrap().is_some());
        }
    }
}

/// A look that panics each time doesn't go on for ever: after a few the
/// re-judge of every stored torrent stands for the scan, and once it has,
/// nothing more is looked for until the rules change.
#[test]
fn a_look_that_panics_each_time_stops() {
    let (_dir, mut store) = on_disk();
    let (path, _) = store.reopen_args().unwrap();
    malware_library(&mut store);
    judged_and_covered(&mut store);
    let filter = loaded(&store);
    crate::caught::tests::crash_on(&path, "scan_look", 1_000);
    let mut scan = ChangeScan::new();
    let turn = |store: &mut Store, scan: &mut ChangeScan, core_due| {
        let r = crate::caught::step(store, "change_scan", |store| {
            scan.turn(store, &filter.current(), core_due, None)
        });
        if matches!(r, Err(Error::Panicked)) {
            scan.start_over();
        }
        r
    };
    for _ in 0..FAILURES_OFF {
        assert!(turn(&mut store, &mut scan, false).is_err());
    }
    // The stop's own write fails: the re-judge isn't due yet, and the scan
    // doesn't give up without it, however often the look panics.
    let read_only = |s: &Store, on: bool| s.connection().pragma_update(None, "query_only", on);
    read_only(&store, true).unwrap();
    let failed = turn(&mut store, &mut scan, false);
    assert!(matches!(failed, Err(Error::Sqlite(_))), "{failed:?}");
    read_only(&store, false).unwrap();
    for _ in 0..FAILURES_OFF {
        scan.start_over();
    }
    assert!(turn(&mut store, &mut scan, false).unwrap().stopped);
    let due = |s: &mut Store| s.core_rejudge_due(lodestar_filter::CORE_VERSION).unwrap();
    assert!(due(&mut store).is_some());
    // The re-judge runs, then is done.
    assert_eq!(turn(&mut store, &mut scan, true).unwrap(), Turn::default());
    judged_and_covered(&mut store);
    for _ in 0..FAILURES_OFF {
        assert!(turn(&mut store, &mut scan, false).is_err());
    }
    for _ in 0..3 {
        assert_eq!(turn(&mut store, &mut scan, false).unwrap(), Turn::default());
    }
    assert!(due(&mut store).is_none());
    scan.engine_changed();
    assert!(
        turn(&mut store, &mut scan, false).is_err(),
        "looked at again"
    );
}
