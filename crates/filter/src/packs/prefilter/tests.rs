use super::*;
use crate::core::Item;
use crate::matcher::Facts;
use crate::packs::Ctx;
use crate::packs::manifest::Manifest;
use crate::readings::Other;
use lodestar_classify::{Classification, classify};
use lodestar_metainfo::TextEncoding;
use proptest::prelude::*;
use proptest::strategy::ValueTree;
use proptest::test_runner::TestRunner;

/// Every rule and its kind of test. A rule [`PackRule::ALL`] gains fails
/// here until it's listed, so no rule is left out of a scan unnoticed.
#[test]
fn every_rule_has_a_gate_decision() {
    use GateKind::*;
    // Each rule's versions the gate was read from: a new version, or a
    // change to the classifier, needs its test read again.
    let table = [
        ("MW-1", Kept, 1),
        ("MW-2", Kept, 2),
        ("MW-3", OneReading, 1),
        ("MW-4", OneReading, 1),
        ("MW-5", OneReading, 1),
        ("MW-6", Kept, 1),
        ("LU-1", Kept, 1),
        ("LU-2", OneReading, 1),
        ("LU-3", Kept, 1),
        ("LU-4", OneReading, 1),
        ("FK-1", Weak, 1),
        ("FK-2", Kept, 2),
        ("FK-4", Kept, 1),
        ("FK-5", Kept, 1),
        ("SP-1", OneReading, 1),
        ("SP-2", OneReading, 1),
        ("SP-3", AtCommit, 1),
        ("SP-4", AtCommit, 1),
        ("SC-1", OneReading, 1),
        ("SC-2", OneReading, 1),
        ("UC-1", OneReading, 1),
        ("UC-2", Kept, 1),
        ("UC-3", Full, 1),
    ];
    assert_eq!(table.len(), PackRule::COUNT);
    let manifest = Manifest::builtin();
    for rule in PackRule::ALL {
        let listed = table.iter().find(|(id, _, _)| *id == rule.id());
        assert_eq!(
            listed.map(|(_, k, _)| *k),
            Some(gate_kind(rule)),
            "{}",
            rule.id()
        );
        let versions: Vec<u32> = manifest
            .entry(rule)
            .versions()
            .iter()
            .map(|v| v.version)
            .collect();
        assert_eq!(
            versions.last().copied(),
            listed.map(|(_, _, v)| *v),
            "{}: read the gate again against its new version",
            rule.id()
        );
    }
    assert_eq!(
        lodestar_classify::CLASSIFY_VERSION,
        5,
        "read the prefilter's classifier conditions again"
    );
}

/// The prefilter's tiny-video size is the classifier's: an HD film just
/// under it is tiny, one at it isn't.
#[test]
fn tiny_video_is_the_classifiers() {
    for (size, tiny) in [(TINY_HD_VIDEO - 1, true), (TINY_HD_VIDEO, false)] {
        let f = files(&[("Film.2021.1080p.WEB-DL.mkv", size)]);
        let class = classify("Film.2021.1080p.WEB-DL", &f);
        let reason = class
            .junk
            .reasons
            .contains(&lodestar_classify::JunkReason::TinyVideo);
        assert_eq!(reason, tiny, "{size}");
        let p = Prefilter::new("Film.2021.1080p.WEB-DL", &f, &Other::none());
        assert_eq!(p.may_match(PackRule::Fk2), tiny, "{size}");
    }
}

fn files(paths: &[(&str, u64)]) -> Vec<FileInfo> {
    paths
        .iter()
        .map(|(p, s)| FileInfo::new(p.split('/').map(str::to_owned).collect(), *s))
        .collect()
}

fn gated(name: &str, paths: &[(&str, u64)]) -> Vec<&'static str> {
    let f = files(paths);
    let p = Prefilter::new(name, &f, &Other::of(name, &f, None));
    PackRule::ALL
        .into_iter()
        .filter(|r| p.may_match(*r))
        .map(PackRule::id)
        .collect()
}

#[test]
fn a_plain_film_passes_only_the_rules_its_files_allow() {
    let hits = gated(
        "Lake.Walk.2021.1080p.WEB-DL.x264-GRP",
        &[("Lake.Walk.2021.1080p.WEB-DL.x264-GRP.mkv", 2 << 30)],
    );
    assert_eq!(hits, ["FK-1", "UC-3"]);
}

/// Ordinary torrents pass few rules: the scan runs the rules on them only
/// where it must.
#[test]
fn ordinary_torrents_pass_few_rules() {
    let mb = 1 << 20;
    let album: Vec<(String, u64)> = (1..=10)
        .map(|i| (format!("Album/{i:02} - Track.flac"), 30 * mb))
        .chain([("Album/cover.jpg".to_owned(), mb)])
        .collect();
    let album: Vec<(&str, u64)> = album.iter().map(|(p, s)| (p.as_str(), *s)).collect();
    for (name, paths, want) in [
        (
            "Show.S01E02.1080p.WEB-DL.x264-GRP",
            &[("Show.S01E02.1080p.WEB-DL.x264-GRP.mkv", 1500 * mb)][..],
            &["FK-1", "UC-3"][..],
        ),
        (
            "Artist - Album (2020) [FLAC]",
            &album[..],
            &["FK-1", "UC-3"][..],
        ),
        (
            "Book Title - Author",
            &[("Book Title - Author.epub", mb)][..],
            &["FK-1", "UC-3"][..],
        ),
        (
            "distro-24.04-desktop-amd64.iso",
            &[("distro-24.04-desktop-amd64.iso", 5000 * mb)][..],
            &["UC-3"][..],
        ),
    ] {
        assert_eq!(gated(name, paths), want, "{name}");
    }
}

#[test]
fn each_kind_of_torrent_passes_its_rule() {
    let mb = 1 << 20;
    for (name, paths, rule) in [
        ("Film 2021 1080p", &[("film.mp4.exe", mb)][..], "MW-1"),
        (
            "Film 2021 1080p",
            &[("film.mkv", 900 * mb), ("run.bat", 1)],
            "MW-2",
        ),
        (
            "Film 2021",
            &[("film.mkv", 900 * mb), ("Codec Setup.exe", 1)],
            "MW-3",
        ),
        ("Film 2021 1080p", &[("film.mkv", mb), ("x.exe", 1)], "MW-4"),
        ("Album", &[("a.mp3", mb), ("x.scr", 1)], "MW-5"),
        (
            "Example Editor v2.1 x64 Crack",
            &[("setup.exe", mb)],
            "MW-6",
        ),
        (
            "Film 2021 1080p",
            &[("film.rar", mb), ("password.txt", 10)],
            "LU-1",
        ),
        ("Pack", &[("a.rar", mb), ("how to open.txt", 10)], "LU-2"),
        ("Film 2021", &[("film.mkv", mb), ("site.url", 1)], "LU-3"),
        (
            "Pack",
            &[("a.rar", mb), ("unlock password.txt", 10)],
            "LU-4",
        ),
        ("Empty", &[("a.mkv", 0)], "FK-4"),
        ("Film 2021 1080p", &[("film.rar", mb)], "FK-5"),
        ("www.site.com - Film", &[("a.mkv", mb)], "SP-1"),
        ("Spotify Premium Free", &[("a.zip", mb)], "SC-1"),
        ("Robux Generator", &[("a.zip", mb)], "SC-2"),
        ("Film 2021 HDCAM x264", &[("a.mkv", mb)], "UC-1"),
    ] {
        assert!(gated(name, paths).contains(&rule), "{rule}: {name}");
    }
    let long = "spam ".repeat(70);
    assert!(gated(&long, &[("a.mkv", 1)]).contains(&"SP-2"));
}

#[test]
fn another_reading_lets_the_text_parts_through() {
    let f = files(&[("film.mkv", 2 << 30)]);
    let utf16 = TextEncoding::for_label(b"utf-16le");
    let other = Other::of("Film", &f, utf16);
    assert!(other.is_some());
    let p = Prefilter::new("Film", &f, &other);
    for rule in [
        PackRule::Sp1,
        PackRule::Sp2,
        PackRule::Sc1,
        PackRule::Mw5,
        PackRule::Lu4,
    ] {
        assert!(p.may_match(rule), "{}", rule.id());
    }
    // The classifier's parts read the kept text in every reading.
    assert!(!p.may_match(PackRule::Mw1));
    assert!(!p.may_match(PackRule::Fk4));
}

/// The words, separators, extensions and sizes the rules and the
/// classifier read, with letters that lowercase to ASCII ones and text in
/// other scripts.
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
    "HAC\u{212A}",
    "free",
    "premium",
    "unlocked",
    "activator",
    "Crack",
    "cracked",
    "keygen",
    "keymaker",
    "pre activated",
    "k'ed",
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

/// Words in other scripts, and a letter outside ASCII that lowercases to
/// a keyword's: a torrent with one has other readings.
const OTHER_SCRIPT: &[&str] = &["Ünlock", "電影", "Фильм", "\u{fffd}"];

/// Files that make the rarer rules match: a lure note beside an archive
/// (LU-1, LU-2, LU-4), an installer beside a film (MW-3, MW-4).
const RARE: &[&[(&str, u64)]] = &[
    &[("Film.rar", 700 << 20), ("Password.txt", 64 * 1024 - 1)],
    &[("Pack.rar", 4 << 30), ("How to open.txt", 10)],
    &[("Pack.zip", 1 << 30), ("Unlock password.txt", 10)],
    &[("Film.mkv", 700 << 20), ("Codec Player Setup.exe", 10)],
    &[("Film.mkv", TINY_HD_VIDEO - 1), ("Install.exe", 10)],
];

/// Folders every file sits in, for a name read from the folder.
const TOP: &[&str] = &["Example Editor v2.1 x64 Keygen", "Film 2021 1080p"];

const SEPS: &[&str] = &[".", " ", "_", "-", " - ", "[", "]", "(", ")"];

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
    "jpg.scr",
    "txt.vbs",
    "EXE",
    "cmd",
    "vbs",
    "vbe",
    "hta",
    "ps1",
    "jar",
    "jse",
    "wsf",
    "htm",
    "",
];

const SIZES: &[u64] = &[
    0,
    10,
    64 * 1024 - 1,
    64 * 1024,
    TINY_HD_VIDEO - 1,
    TINY_HD_VIDEO,
    700 << 20,
    4 << 30,
];

const DIRS: &[&str] = &[
    "BDMV",
    "VIDEO_TS",
    "Sample",
    "Subs",
    "Film 2021",
    "Crack",
    "電影",
];

fn word() -> impl Strategy<Value = &'static str> {
    prop_oneof![
        12 => prop::sample::select(WORDS),
        1 => prop::sample::select(OTHER_SCRIPT),
    ]
}

fn text(max: usize) -> impl Strategy<Value = String> {
    prop::collection::vec((word(), prop::sample::select(SEPS)), 1..max).prop_map(|parts| {
        parts
            .into_iter()
            .map(|(w, s)| format!("{w}{s}"))
            .collect::<String>()
    })
}

fn file() -> impl Strategy<Value = FileInfo> {
    (
        prop::collection::vec(prop::sample::select(DIRS), 0..2),
        text(4),
        prop::sample::select(EXTS),
        prop::sample::select(SIZES),
        prop::bool::weighted(0.1),
    )
        .prop_map(|(dirs, stem, ext, size, padding)| {
            if padding {
                let mut f = FileInfo::new(vec![".pad".into(), size.to_string()], size);
                f.padding = true;
                f.claims_padding = true;
                return f;
            }
            let mut path: Vec<String> = dirs.into_iter().map(str::to_owned).collect();
            path.push(if ext.is_empty() {
                stem
            } else {
                format!("{stem}.{ext}")
            });
            FileInfo::new(path, size)
        })
}

#[derive(Debug, Clone)]
struct Case {
    name: String,
    files: Vec<FileInfo>,
    neutral: Vec<String>,
    legacy: Option<&'static str>,
}

fn case() -> impl Strategy<Value = Case> {
    (
        text(10),
        prop::bool::weighted(0.05),
        prop::collection::vec(file(), 0..6),
        prop::option::weighted(0.3, prop::sample::select(RARE)),
        prop::option::weighted(0.1, prop::sample::select(TOP)),
        prop::collection::vec(word(), 0..3),
        (prop::sample::select(LEGACY), prop::bool::weighted(0.01)),
    )
        .prop_map(
            |(name, stuffed, mut files, rare, top, neutral, (legacy, many))| {
                if many {
                    // More files than the rules read, ahead of the others.
                    let mut more: Vec<FileInfo> = (0..crate::MATCH_FILES)
                        .map(|i| FileInfo::new(vec![format!("part{i}.txt")], 10))
                        .collect();
                    more.append(&mut files);
                    files = more;
                }
                files.extend(
                    rare.into_iter()
                        .flatten()
                        .map(|(p, s)| FileInfo::new(vec![(*p).to_owned()], *s)),
                );
                if let Some(top) = top {
                    for f in files.iter_mut().filter(|f| !f.padding) {
                        f.path.insert(0, top.to_owned());
                    }
                }
                (name, stuffed, files, neutral, legacy)
            },
        )
        .prop_map(|(name, stuffed, files, neutral, legacy)| Case {
            // A name over 300 characters, its words repeated (SP-2).
            name: if stuffed {
                name.repeat(300 / name.len().max(1) + 2)
            } else {
                name
            },
            files,
            neutral: neutral
                .into_iter()
                .map(crate::matcher::neutral_key)
                .filter(|k| !k.is_empty())
                .collect(),
            legacy,
        })
}

/// The rules some version of which matches `c`, in any reading, as
/// detection classified it or as an Adult reading, with and without its
/// Neutralize entries.
fn matching(c: &Case, manifest: &Manifest) -> Vec<PackRule> {
    let class = classify(&c.name, &c.files);
    let adult = class.as_adult();
    let mut views: Vec<(String, Vec<FileInfo>)> = vec![(c.name.clone(), c.files.clone())];
    let other = Other::of(&c.name, &c.files, legacy(c));
    let _ = other.each_view(|n, f| views.push((n.to_owned(), f.to_vec())));
    let mut out = Vec::new();
    for rule in PackRule::ALL {
        let hit = [&class, &adult].into_iter().any(|cl: &Classification| {
            let facts = Facts {
                class: cl,
                size: 0,
                piece_len: 0,
                flags: 0,
                discovered_at: 0,
                now: 0,
            };
            views.iter().any(|(name, files)| {
                let item = Item {
                    hashes: &[[0; 20]],
                    name,
                    files,
                    content_type: cl.content_type,
                };
                [&c.neutral[..], &[]].into_iter().any(|neutral| {
                    let ctx = Ctx::new(&item, &facts, neutral);
                    manifest
                        .entry(rule)
                        .versions()
                        .iter()
                        .any(|v| v.matches(rule, &ctx) == Some(true))
                })
            })
        });
        if hit {
            out.push(rule);
        }
    }
    out
}

/// Holds the gate against every match of `c`, and returns them.
fn check(c: &Case, manifest: &Manifest) -> Result<Vec<PackRule>, String> {
    let other = Other::of(&c.name, &c.files, legacy(c));
    let p = Prefilter::new(&c.name, &c.files, &other);
    let hits = matching(c, manifest);
    for rule in &hits {
        if !p.may_match(*rule) {
            return Err(format!("{} matches and the gate says no: {c:?}", rule.id()));
        }
    }
    Ok(hits)
}

/// Legacy encodings the store records: none, ASCII-compatible ones, and
/// ones that aren't (UTF-16, ISO-2022-JP).
const LEGACY: &[Option<&str>] = &[
    None,
    Some("shift_jis"),
    Some("gbk"),
    Some("utf-8"),
    Some("utf-16le"),
    Some("iso-2022-jp"),
];

/// Cases per run. CI runs the default; `PREFILTER_CASES` runs more.
fn cases() -> u32 {
    std::env::var("PREFILTER_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(1500)
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(cases()))]

    /// The gate says no only where no version of the rule matches.
    #[test]
    fn the_gate_never_refuses_a_match(c in case()) {
        let manifest = Manifest::builtin();
        if let Err(e) = check(&c, &manifest) {
            prop_assert!(false, "{}", e);
        }
    }
}

/// The reach test's cases, from a fixed seed.
const REACH_CASES: u32 = 1500;

/// Each rule a scan can match matches at least this often in the reach
/// test, with one reading.
const MIN_MATCHES: usize = 5;

fn legacy(c: &Case) -> Option<TextEncoding> {
    c.legacy.and_then(|l| TextEncoding::for_label(l.as_bytes()))
}

/// The generated torrents reach every rule a scan can match, so the
/// property above tests each one.
#[test]
fn the_generator_reaches_every_rule() {
    let manifest = Manifest::builtin();
    let mut runner = TestRunner::deterministic();
    let strategy = case();
    // Matches in torrents with one reading, where every part of the gate
    // is tested.
    let mut seen = [0usize; PackRule::COUNT];
    for _ in 0..REACH_CASES {
        let c = strategy.new_tree(&mut runner).expect("a case").current();
        let one = !Other::of(&c.name, &c.files, legacy(&c)).is_some();
        for rule in check(&c, &manifest).unwrap_or_else(|e| panic!("{e}")) {
            seen[rule.index()] += usize::from(one);
        }
    }
    for rule in PackRule::ALL {
        if gate_kind(rule) == GateKind::AtCommit {
            assert_eq!(seen[rule.index()], 0, "{}", rule.id());
        } else {
            assert!(
                seen[rule.index()] >= MIN_MATCHES,
                "{} matched {} times",
                rule.id(),
                seen[rule.index()]
            );
        }
    }
}

/// The exact check's cases per run: 400 in CI, `PREFILTER_CASES` for more.
fn exact_cases() -> u32 {
    std::env::var("PREFILTER_CASES")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(400)
}

/// An engine with every pack on, each rule at the version this build
/// ships.
fn every_pack_on() -> crate::Engine {
    use crate::packs::upgrade::{PackVersions, Rows, current_record};
    let lists = crate::Lists {
        sexual: crate::TermSet::default(),
        child_roles: crate::TermSet::default(),
        codes: crate::TermSet::default(),
    };
    let mut e = crate::Engine::new(crate::Core::new(
        lists,
        crate::CsList::default(),
        crate::Switches::default(),
    ));
    e.packs = crate::PackSwitches::all();
    let record = current_record(&e.manifest).encode();
    e.pack_versions = PackVersions::resolve(
        &e.manifest,
        &Rows {
            applied: [Some(Ok(record.clone())), Some(Ok(record))],
            marker: Some(Ok("1".into())),
        },
    );
    e
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(exact_cases()))]

    /// The exact check a scan runs says yes wherever a rule matches the
    /// torrent as it is, and the gate lets through whatever it says yes to.
    #[test]
    fn the_exact_check_finds_every_match_inside_the_gate(c in case()) {
        let engine = every_pack_on();
        let other = Other::of(&c.name, &c.files, legacy(&c));
        let gate = Prefilter::new(&c.name, &c.files, &other);
        let class = classify(&c.name, &c.files);
        let adult = class.as_adult();
        let mut views: Vec<(String, Vec<FileInfo>)> = vec![(c.name.clone(), c.files.clone())];
        let _ = other.each_view(|n, f| views.push((n.to_owned(), f.to_vec())));
        for rule in PackRule::ALL {
            // The rule as this build ships it, on any reading.
            let matched = [&class, &adult].into_iter().any(|cl: &Classification| {
                let facts = Facts { class: cl, size: 0, piece_len: 0, flags: 0, discovered_at: 0, now: 0 };
                views.iter().any(|(name, files)| {
                    let item = Item { hashes: &[], name, files, content_type: cl.content_type };
                    Ctx::new(&item, &facts, &[]).matches(rule)
                })
            });
            let exact = scan_matches(&engine, &c.name, &c.files, &other, false, &[rule]);
            prop_assert!(!matched || exact, "{} matches and the exact check says no: {:?}", rule.id(), c);
            prop_assert!(!exact || gate.may_match(rule), "{} passes the exact check and not the gate: {:?}", rule.id(), c);
        }
    }
}

#[test]
fn the_exact_check_reads_every_reading_and_not_junk() {
    let engine = every_pack_on();
    let f = files(&[("Film.2021.1080p.mkv", 900 << 20), ("site.url", 1)]);
    // LU-3: a web shortcut in a film.
    let other = Other::none();
    assert!(scan_matches(
        &engine,
        "Film.2021.1080p",
        &f,
        &other,
        false,
        &[PackRule::Lu3]
    ));
    // Your Not junk correction takes the classifier's reasons away.
    assert!(!scan_matches(
        &engine,
        "Film.2021.1080p",
        &f,
        &other,
        true,
        &[PackRule::Lu3]
    ));
    // A rule it isn't asked about.
    assert!(!scan_matches(
        &engine,
        "Film.2021.1080p",
        &f,
        &other,
        false,
        &[PackRule::Sp1]
    ));
    // Another reading too large to read again counts as a match.
    let many: Vec<FileInfo> = (0..200_000)
        .map(|i| FileInfo::new(vec!["\u{8a9e}".repeat(40), format!("{i}.txt")], 1))
        .collect();
    let too_large = Other::of("\u{8a9e}", &many, None);
    assert!(too_large.each_view(|_, _| {}).is_err());
    assert!(scan_matches(
        &engine,
        "\u{8a9e}",
        &many,
        &too_large,
        false,
        &[PackRule::Sp1]
    ));
}
