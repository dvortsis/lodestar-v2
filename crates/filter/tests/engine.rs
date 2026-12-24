//! Layer precedence (§20.1) with neutral stand-in terms: `lexa` for a
//! sexual term, `rolea` for a child role.

use lodestar_classify::{ContentType, FileInfo, classify};
use lodestar_filter::{
    Action, Allow, Core, CoreRule, CsList, Engine, Exception, Facts, Item, Lists, Match, Origin,
    Override, Pack, PackRule, PackSwitches, RuleRef, Strength, Switches, TermSet, UserRule,
};
use lodestar_search::parse;

fn engine() -> Engine {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    let mut e = Engine::new(Core::new(lists, CsList::default(), Switches::default()));
    e.packs = PackSwitches::all();
    e
}

const H: [u8; 20] = [7; 20];

fn judge(e: &Engine, name: &str, paths: &[(&str, u64)], now: i64) -> lodestar_filter::Verdict {
    let f: Vec<FileInfo> = paths
        .iter()
        .map(|(p, s)| FileInfo::new(p.split('/').map(str::to_owned).collect(), *s))
        .collect();
    let class = classify(name, &f);
    let facts = Facts {
        class: &class,
        size: f.iter().map(|x| x.size).sum(),
        piece_len: 1 << 20,
        flags: 0,
        discovered_at: now,
        now,
    };
    let item = Item {
        hashes: &[H],
        name,
        files: &f,
        content_type: class.content_type,
    };
    e.judge(&item, Some(&facts), now)
}

fn rule(e: &Engine, name: &str, paths: &[(&str, u64)]) -> Option<RuleRef> {
    judge(e, name, paths, 1000).decision.map(|d| d.rule)
}

const VIDEO: &[(&str, u64)] = &[("a.mkv", 2 << 30)];

fn keyword(k: &str, strength: Strength) -> Override {
    Override {
        id: 1,
        what: Match::Keyword(k.into()),
        strength,
        scope: None,
        expires_at: None,
        shadow_until: None,
    }
}

/// A Neutralize entry on a word the torrent doesn't have leaves the
/// core's decision as it was: the core then reuses the entries' read of
/// the name and paths, which must stay aligned with the files it reads
/// (padding files, a path read differently whole, paths of one segment).
#[test]
fn the_core_decides_alike_with_an_entrys_read() {
    let mut plain = engine();
    plain.packs = PackSwitches::default();
    let mut with = plain.clone();
    with.overrides = vec![keyword("zzunrelated", Strength::Neutralize)].into();
    let cases: &[(&str, &[(&str, u64)])] = &[
        ("x", &[("l.e.x/a.16yo.mkv", 1), ("lexa/16yo.mkv", 1)]),
        ("x", &[("l.e.x/a.16yo.mkv", 1), ("b.mkv", 1)]),
        ("lexa", &[("pad/16yo", 1), ("x.mkv", 1)]),
        (
            "x",
            &[("a/b/rolea.mkv", 1), ("a/b/lexa.mkv", 1), ("c.srt", 1)],
        ),
        ("x", &[("y.mkv", 1)]),
    ];
    for &(name, paths) in cases {
        let f: Vec<FileInfo> = paths
            .iter()
            .enumerate()
            .map(|(i, (p, s))| {
                let mut f = FileInfo::new(p.split('/').map(str::to_owned).collect(), *s);
                // The first file of the third case is padding.
                f.padding = name == "lexa" && i == 0;
                f
            })
            .collect();
        let class = classify(name, &f);
        let facts = Facts {
            class: &class,
            size: 1,
            piece_len: 1 << 20,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let item = Item {
            hashes: &[H],
            name,
            files: &f,
            content_type: class.content_type,
        };
        let a = plain.judge(&item, Some(&facts), 0).decision;
        let b = with.judge(&item, Some(&facts), 0).decision;
        assert_eq!(a, b, "{name} {paths:?}");
    }
    assert!(
        rule(&plain, "x", &[("lexa/16yo.mkv", 1)]).is_some_and(|r| matches!(r, RuleRef::Core(_))),
        "the cases reach the core"
    );
}

#[test]
fn the_floor_is_final() {
    let mut e = engine();
    e.core.cs.add_hash(H, Origin::Confirmed);
    e.overrides.push(Override {
        what: Match::Hashes(vec![H]),
        ..keyword("x", Strength::Override)
    });
    e.allow.push(Allow {
        id: 1,
        query: parse("anything").unwrap(),
    });
    assert_eq!(
        rule(&e, "Anything", VIDEO),
        Some(RuleRef::Core(CoreRule::Cs1a))
    );
}

#[test]
fn overrides_pass_the_core_and_neutralize_only_their_word() {
    let mut e = engine();
    let name = "Series rolea lexa";
    assert_eq!(rule(&e, name, VIDEO), Some(RuleRef::Core(CoreRule::Cs4a)));
    e.overrides = vec![keyword("series", Strength::Override)].into();
    assert_eq!(rule(&e, name, VIDEO), None);
    // Scoped to adult: no longer covers this video.
    e.overrides[0].scope = Some(parse("type:adult").unwrap());
    assert_eq!(rule(&e, name, VIDEO), Some(RuleRef::Core(CoreRule::Cs4a)));
    // Neutralize: the word stops counting, other evidence still does.
    e.overrides = vec![keyword("lexa", Strength::Neutralize)].into();
    assert_eq!(rule(&e, name, VIDEO), None);
    let with_age = "Series 15yo lexa rolea";
    e.overrides = vec![keyword("rolea", Strength::Neutralize)].into();
    assert_eq!(
        rule(&e, with_age, VIDEO),
        Some(RuleRef::Core(CoreRule::Cs2a))
    );
    // Expired entries and shadow entries don't release.
    e.overrides = vec![Override {
        expires_at: Some(500),
        ..keyword("series", Strength::Override)
    }]
    .into();
    assert_eq!(rule(&e, name, VIDEO), Some(RuleRef::Core(CoreRule::Cs4a)));
    e.overrides = vec![Override {
        shadow_until: Some(2000),
        ..keyword("series", Strength::Override)
    }]
    .into();
    let v = judge(&e, name, VIDEO, 1000);
    assert_eq!(
        v.decision.map(|d| d.rule),
        Some(RuleRef::Core(CoreRule::Cs4a))
    );
    assert_eq!(v.shadow[0].rule, RuleRef::Override(1));
}

#[test]
fn exceptions_cover_one_rule_only() {
    let mut e = engine();
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::Core(CoreRule::Cs4a),
        what: Match::Hashes(vec![H]),
    });
    assert_eq!(rule(&e, "Series rolea lexa", VIDEO), None);
    // CS-2a still checks it.
    assert_eq!(
        rule(&e, "Series rolea lexa 15yo", VIDEO),
        Some(RuleRef::Core(CoreRule::Cs2a))
    );
}

/// An exception releases only its own rule: where it releases the rule
/// that holds a torrent the classifier would class as Adult but for
/// counter words, the Adult rules still read it.
#[test]
fn an_exception_leaves_the_adult_reading() {
    let mut e = engine();
    // The counter word is far enough from the pair that CSX-2 leaves it.
    let name = "Series xxx documentary w w w w w w w w rolea lexa";
    assert_eq!(rule(&e, name, VIDEO), Some(RuleRef::Core(CoreRule::Cs4a)));
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::Core(CoreRule::Cs4a),
        what: Match::Hashes(vec![H]),
    });
    assert_eq!(rule(&e, name, VIDEO), Some(RuleRef::Core(CoreRule::Cs5a)));
}

/// A name with a word that only looks like an entry's or an exception's
/// stays held, and one with the word itself is released.
#[test]
fn a_look_alike_of_a_keyword_releases_nothing() {
    let cs4a = RuleRef::Core(CoreRule::Cs4a);
    let mut entry = engine();
    entry.overrides.push(keyword("garden", Strength::Override));
    let mut exception = engine();
    exception.exceptions.push(Exception {
        id: 1,
        rule: cs4a,
        what: Match::Keyword("garden".into()),
    });
    for e in [entry, exception] {
        assert_eq!(rule(&e, "Series rolea lexa garden", VIDEO), None);
        for word in ["g\u{1D00}rden", "gard\u{1D07}n", "gar\u{1D05}en"] {
            let name = format!("Series rolea lexa {word}");
            assert_eq!(rule(&e, &name, VIDEO), Some(cs4a), "{name}");
        }
    }
}

/// An override that releases a torrent in one reading holds nothing in
/// the other: where it matches only in the joined reading, the earlier
/// reading is judged on its own work, and a torrent the core finds
/// nothing in stays unheld.
#[test]
fn an_override_in_one_reading_holds_nothing_in_the_other() {
    let mut e = engine();
    // A pair within the Adult window but not the others', and a word
    // joined only in the joined reading (the mark reads as nothing there
    // and as a break in the earlier one).
    let name = "Series pla\u{2065}inword rolea w w w w w w w w w lexa";
    assert_eq!(rule(&e, name, VIDEO), None);
    e.overrides.push(keyword("plainword", Strength::Override));
    let v = judge(&e, name, VIDEO, 1000);
    assert!(
        v.decision
            .as_ref()
            .is_none_or(|d| d.rule != RuleRef::Core(CoreRule::Cs0a)),
        "{:?}",
        v.decision
    );
}

/// An exception on a rule that doesn't hold the torrent leaves the core
/// judging it as it would without one: a torrent a switched-on rule holds
/// is held by it, however large its file list.
#[test]
fn an_unrelated_exception_leaves_the_holding_rule() {
    let paths: Vec<String> = (0..2_000)
        .map(|i| format!("{}/part {i}.mkv", "folder ".repeat(70)))
        .collect();
    let files: Vec<(&str, u64)> = paths.iter().map(|p| (p.as_str(), 1 << 20)).collect();
    let name = "Series xxx documentary w w w w w w w w rolea lexa";
    let mut e = engine();
    assert_eq!(rule(&e, name, &files), Some(RuleRef::Core(CoreRule::Cs4a)));
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::Core(CoreRule::Cs3a),
        what: Match::Hashes(vec![H]),
    });
    assert_eq!(rule(&e, name, &files), Some(RuleRef::Core(CoreRule::Cs4a)));
}

#[test]
fn your_rules_with_unless_and_shadow() {
    let mut e = engine();
    e.rules.push(UserRule {
        id: 3,
        query: parse("cam | telesync").unwrap(),
        action: Action::Hide,
        enabled: true,
        shadow_until: None,
        unless: Some(parse("year:<1990").unwrap()),
    });
    assert_eq!(rule(&e, "Movie 2023 CAM", VIDEO), Some(RuleRef::User(3)));
    assert_eq!(rule(&e, "Movie 1985 CAM", VIDEO), None);
    e.rules[0].shadow_until = Some(5000);
    let v = judge(&e, "Movie 2023 CAM", VIDEO, 1000);
    assert!(v.decision.is_none());
    assert_eq!(v.shadow[0].rule, RuleRef::User(3));
    e.rules[0].enabled = false;
    // UC-1 is pending on a store never seeded (it was added after RP-0),
    // so it's in shadow too; the switched-off rule isn't.
    let v = judge(&e, "Movie 2023 CAM", VIDEO, 1000);
    let shadow: Vec<RuleRef> = v.shadow.iter().map(|s| s.rule).collect();
    assert_eq!(shadow, [RuleRef::Pack(PackRule::Uc1)]);
}

#[test]
fn always_allow_skips_rules_and_packs_but_not_the_core() {
    let mut e = engine();
    let exe = &[("Movie.2019.mp4.exe", 2_000_000u64)][..];
    assert_eq!(
        rule(&e, "Movie 2019", exe),
        Some(RuleRef::Pack(PackRule::Mw1))
    );
    e.allow.push(Allow {
        id: 1,
        query: parse("movie").unwrap(),
    });
    assert_eq!(rule(&e, "Movie 2019", exe), None);
    assert_eq!(
        rule(&e, "Movie rolea lexa", VIDEO),
        Some(RuleRef::Core(CoreRule::Cs4a))
    );
}

#[test]
fn packs_switch_and_take_exceptions() {
    let mut e = engine();
    let exe = &[("Movie.2019.mp4.exe", 2_000_000u64)][..];
    e.packs.rules_off.insert(PackRule::Mw1);
    assert_eq!(rule(&e, "Movie 2019", exe), None);
    e.packs = PackSwitches::all();
    e.packs.on.remove(&Pack::Malware);
    assert_eq!(rule(&e, "Movie 2019", exe), None);
    e.packs = PackSwitches::all();
    e.exceptions.push(Exception {
        id: 2,
        rule: RuleRef::Pack(PackRule::Mw1),
        what: Match::Query(parse("movie").unwrap()),
    });
    assert_eq!(rule(&e, "Movie 2019", exe), None);
}

#[test]
fn rule_ids_round_trip() {
    for r in [
        RuleRef::Core(CoreRule::Cs2a),
        RuleRef::Pack(PackRule::Sc1),
        RuleRef::List(4),
        RuleRef::User(12),
        RuleRef::Override(9),
    ] {
        assert_eq!(RuleRef::from_id(&r.id()), Some(r));
    }
    assert_eq!(RuleRef::from_id("X-1"), None);
    assert_eq!(RuleRef::from_id("U-x"), None);
}

#[test]
fn prefetch_refusal_stays_conservative() {
    use std::collections::HashSet;
    use std::sync::Arc;
    let mut e = engine();
    e.set_list(
        Some(lodestar_filter::ListLayer {
            id: 1,
            action: Action::Drop,
            hashes: Arc::new(HashSet::from([H])),
        }),
        1,
    );
    assert!(e.blocked_hash(&[H]).is_some());
    // An allow query might match once the name is known: judge later.
    e.allow.push(Allow {
        id: 1,
        query: parse("x").unwrap(),
    });
    assert!(e.blocked_hash(&[H]).is_none());
    let _ = ContentType::Video;
}

/// A store's rule set with no switch rows reads every pack as off
/// (`load::pack_switches`). §2.8's "off until chosen" is superseded by
/// §2.39: a fresh data directory gets an explicit on row for every pack
/// when `packs::upgrade::ensure_seeded` runs at start (RP-DEF), which this
/// in-memory store never does.
#[test]
fn a_store_with_no_switch_rows_loads_with_no_pack_on() {
    let store =
        lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
    let mut e = engine();
    e.packs = PackSwitches::all();
    let notes = e.load_rules(&store.rule_set().unwrap());
    assert!(notes.is_empty(), "{notes:?}");
    assert_eq!(e.packs, PackSwitches::default());
    assert!(PackRule::ALL.iter().all(|r| !e.packs.is_on(*r)));
}

/// `judge_classified` on a single-file torrent.
fn classified(
    e: &Engine,
    name: &str,
    size: u64,
) -> (lodestar_filter::Verdict, Option<bool>, ContentType) {
    let f = vec![FileInfo::new(vec![format!("{name}.mp4")], size)];
    let class = classify(name, &f);
    let facts = Facts {
        class: &class,
        size,
        piece_len: 1 << 20,
        flags: 0,
        discovered_at: 1000,
        now: 1000,
    };
    let item = Item {
        hashes: &[H],
        name,
        files: &f,
        content_type: class.content_type,
    };
    let (v, c) = e.judge_classified(&item, Some(&facts), 1000);
    (v, c, class.content_type)
}

/// A child-role and a sexual stand-in ten words apart: beyond the general
/// window (CS-4a, 8) and within the Adult-only one (CS-5a, 12).
const SPREAD: &str = "Rolea one two three four five six seven eight nine Lexa";

#[test]
fn an_is_adult_rule_adds_the_adult_only_core() {
    let mut e = engine();
    e.packs = PackSwitches::default();
    let name = format!("Studiox {SPREAD}");
    let (v, c, detected) = classified(&e, &name, 900 << 20);
    assert_ne!(
        detected,
        ContentType::Adult,
        "detection doesn't call it adult"
    );
    assert_eq!(v.decision, None, "and the general core misses it");
    assert_eq!(c, None);

    e.load_class_rules(&[(1, "studiox".into(), true)]);
    let (v, c, _) = classified(&e, &name, 900 << 20);
    assert_eq!(c, Some(true));
    let d = v.decision.expect("judged as adult too");
    assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a));
    assert_eq!(d.action, Action::Quarantine);
    // Plain `judge` stays on detection's classification.
    assert_eq!(
        judge(&e, &name, &[(&format!("{name}.mp4"), 900 << 20)], 1000).decision,
        None
    );
}

#[test]
fn a_not_adult_rule_keeps_the_adult_only_core() {
    let mut e = engine();
    e.packs = PackSwitches::default();
    let name = format!("Some.Title.XXX {SPREAD}");
    e.load_class_rules(&[(1, "rolea".into(), false)]);
    let (v, c, detected) = classified(&e, &name, 900 << 20);
    assert_eq!(detected, ContentType::Adult);
    assert_eq!(c, Some(false));
    assert_eq!(
        v.decision.map(|d| d.rule),
        Some(RuleRef::Core(CoreRule::Cs5a))
    );
}

#[test]
fn the_stricter_verdict_wins_and_the_newest_class_rule_decides() {
    let mut e = engine();
    e.packs = PackSwitches::default();
    // Your rule hides adult torrents; an Is adult rule brings it in.
    e.rules = vec![UserRule {
        id: 1,
        query: parse("type:adult").unwrap(),
        action: Action::Hide,
        enabled: true,
        shadow_until: None,
        unless: None,
    }]
    .into();
    e.load_class_rules(&[(1, "studiox".into(), true)]);
    let (v, _, _) = classified(&e, "Studiox Holiday Film", 900 << 20);
    assert_eq!(
        v.decision.map(|d| (d.rule, d.action)),
        Some((RuleRef::User(1), Action::Hide))
    );
    // Newest wins: a later Not adult rule for the same word.
    e.load_class_rules(&[(1, "studiox".into(), true), (2, "studiox".into(), false)]);
    let (v, c, _) = classified(&e, "Studiox Holiday Film", 900 << 20);
    assert_eq!(c, Some(false));
    assert_eq!(v.decision, None);
    // Rules nothing matches never decide.
    assert_eq!(classified(&e, "Other Holiday Film", 900 << 20).1, None);
}

/// Two judgments that hold a torrent alike by the action keep the hold
/// that lasts: your rule holds it as found, and the Adult-only core as
/// Adult.
#[test]
fn a_tie_keeps_the_hold_that_lasts() {
    let mut e = engine();
    e.packs = PackSwitches::default();
    e.rules = vec![UserRule {
        id: 1,
        query: parse("studiox").unwrap(),
        action: Action::Quarantine,
        enabled: true,
        shadow_until: None,
        unless: None,
    }]
    .into();
    let name = format!("Studiox {SPREAD}");
    let by = |e: &Engine| classified(e, &name, 900 << 20).0.decision.map(|d| d.rule);
    assert_eq!(by(&e), Some(RuleRef::User(1)));
    e.load_class_rules(&[(1, "studiox".into(), true)]);
    assert_eq!(by(&e), Some(RuleRef::Core(CoreRule::Cs5a)));
}

/// Held by a pack rule under this name ([`spam_rule`]).
const SPAM: &str = "www.example-site.com - Some Movie 2019";

fn spam_rule(paths: &[(&str, u64)]) -> RuleRef {
    let by = rule(&engine(), SPAM, paths);
    assert!(matches!(by, Some(RuleRef::Pack(_))), "{by:?}");
    by.unwrap()
}

fn infos(paths: &[(&str, u64)]) -> Vec<FileInfo> {
    paths
        .iter()
        .map(|(p, s)| FileInfo::new(vec![(*p).to_owned()], *s))
        .collect()
}

/// An engine with one exception, to `rule`, by the payload of `paths`.
fn by_payload(rule: RuleRef, paths: &[(&str, u64)]) -> Engine {
    let mut e = engine();
    e.exceptions.push(Exception {
        id: 1,
        rule,
        what: Match::Payload(lodestar_filter::payload_sig(&infos(paths)).unwrap().sig),
    });
    e
}

/// An exception by payload, on a small payload and on a large one, to a
/// pack rule and to a child-safety rule.
#[test]
fn exception_scope() {
    let small: &[(&str, u64)] = &[("Some.Movie.2019.mkv", 10_000)];
    let large: &[(&str, u64)] = &[("Some.Movie.2019.mkv", 900 << 20)];
    let specific = |p| lodestar_filter::payload_sig(&infos(p)).unwrap().specific;
    assert!(!specific(small) && specific(large));
    for (paths, released) in [(small, false), (large, true)] {
        let by = spam_rule(paths);
        let after = rule(&by_payload(by, paths), SPAM, paths);
        assert_eq!(after == Some(by), !released, "{paths:?}: {after:?}");
        let core = RuleRef::Core(CoreRule::Cs4a);
        let e = by_payload(core, paths);
        assert!(e.exceptions[0].validate().is_err());
        assert_eq!(rule(&e, "Series rolea lexa", paths), Some(core));
    }
}

/// No child-safety rule takes an exception by payload; each unlocked one
/// takes it by the exact torrent and by query.
#[test]
fn core_exceptions_name_the_torrent() {
    for r in CoreRule::ALL {
        let valid = |what| {
            let rule = RuleRef::Core(r);
            Exception { id: 1, rule, what }.validate().is_ok()
        };
        assert!(!valid(Match::Payload(1)), "{r:?}");
        assert_eq!(valid(Match::Hashes(vec![H])), !r.locked(), "{r:?}");
        let q = lodestar_search::parse("alpha").unwrap();
        assert_eq!(valid(Match::Query(q)), !r.locked(), "{r:?}");
    }
    let mut e = engine();
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::Core(CoreRule::Cs4a),
        what: Match::Hashes(vec![H]),
    });
    assert_eq!(rule(&e, "Series rolea lexa", VIDEO), None);
}

/// Exceptions as stored rows, loaded and judged: to a child-safety rule,
/// the one by hash applies and the one by payload doesn't.
#[test]
fn stored_core_exceptions_name_the_torrent() {
    use lodestar_filter::load::{KIND_HASHES, KIND_PAYLOAD};
    let core = RuleRef::Core(CoreRule::Cs4a);
    let sig = lodestar_filter::payload_sig(&infos(VIDEO)).unwrap().sig;
    for (kind, value, want) in [
        (KIND_PAYLOAD, sig.to_be_bytes().to_vec(), Some(core)),
        (KIND_HASHES, H.to_vec(), None),
    ] {
        let mut e = engine();
        e.load_rules(&lodestar_store::RuleSet {
            exceptions: vec![lodestar_store::ExceptionRow {
                id: 1,
                rule: core.id(),
                kind,
                value,
            }],
            ..Default::default()
        });
        assert_eq!(e.exceptions.len(), 1);
        assert_eq!(rule(&e, "Series rolea lexa", VIDEO), want, "{kind}");
    }
}

/// An override entry that names a payload releases nothing, however it
/// was stored.
#[test]
fn an_override_never_matches_by_payload() {
    for (name, paths) in [
        ("Series rolea lexa", VIDEO),
        (SPAM, &[("Some.Movie.2019.mkv", 900 << 20)][..]),
    ] {
        let held = rule(&engine(), name, paths);
        assert!(held.is_some());
        let mut e = engine();
        e.overrides.push(Override {
            id: 1,
            what: Match::Payload(lodestar_filter::payload_sig(&infos(paths)).unwrap().sig),
            strength: Strength::Override,
            scope: None,
            expires_at: None,
            shadow_until: None,
        });
        assert_eq!(rule(&e, name, paths), held);
    }
}

/// An exception by payload, on a complete file list and on a partial one.
#[test]
fn exception_scope_lists() {
    let paths: &[(&str, u64)] = &[("Some.Movie.2019.mkv", 900 << 20)];
    let by = spam_rule(paths);
    let e = by_payload(by, paths);
    let f = infos(paths);
    let class = classify(SPAM, &f);
    let item = Item {
        hashes: &[H],
        name: SPAM,
        files: &f,
        content_type: class.content_type,
    };
    for (flags, held) in [(0, false), (lodestar_store::flags::FILES_PARTIAL, true)] {
        let facts = Facts {
            class: &class,
            size: f.iter().map(|x| x.size).sum(),
            piece_len: 1 << 20,
            flags,
            discovered_at: 1000,
            now: 1000,
        };
        let v = e.judge(&item, Some(&facts), 1000);
        assert_eq!(v.decision.map(|d| d.rule) == Some(by), held, "{flags:#x}");
    }
}

mod exception_scope_props {
    use super::*;
    use proptest::prelude::*;

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// An exception on a torrent's own payload never reaches CS-4a.
        #[test]
        fn by_own_payload(
            sizes in proptest::collection::vec(
                prop_oneof![1u64..1 << 16, 1u64..1 << 22, (1u64 << 16)..(1 << 30)],
                1..6,
            ),
        ) {
            let name = "Series rolea lexa";
            let names: Vec<String> = (0..sizes.len()).map(|i| format!("f{i}.mkv")).collect();
            let paths: Vec<(&str, u64)> =
                names.iter().map(String::as_str).zip(sizes.iter().copied()).collect();
            let core = RuleRef::Core(CoreRule::Cs4a);
            prop_assume!(rule(&engine(), name, &paths) == Some(core));
            prop_assert_eq!(rule(&by_payload(core, &paths), name, &paths), Some(core));
        }
    }
}

mod size_props {
    use super::*;
    use proptest::prelude::*;

    /// How CS-4a's torrent is judged with `size` stated and `flags`.
    fn judged(e: &Engine, f: &[FileInfo], size: u64, flags: i64) -> Option<RuleRef> {
        let name = "Series rolea lexa";
        let class = classify(name, f);
        let facts = Facts {
            class: &class,
            size,
            piece_len: 1 << 20,
            flags,
            discovered_at: 1000,
            now: 1000,
        };
        let item = Item {
            hashes: &[H],
            name,
            files: f,
            content_type: class.content_type,
        };
        e.judge(&item, Some(&facts), 1000).decision.map(|d| d.rule)
    }

    /// Engines where a query with `size:` lets the torrent through: as an
    /// exception, an override entry, and an override entry's scope.
    fn releasing(query: &str) -> [Engine; 3] {
        let q = || parse(query).unwrap();
        let entry = |what, scope| Override {
            id: 1,
            what,
            strength: Strength::Override,
            scope,
            expires_at: None,
            shadow_until: None,
        };
        let mut by_exception = engine();
        by_exception.exceptions.push(Exception {
            id: 1,
            rule: RuleRef::Core(CoreRule::Cs4a),
            what: Match::Query(q()),
        });
        let mut by_override = engine();
        by_override.overrides.push(entry(Match::Query(q()), None));
        let mut by_scope = engine();
        by_scope
            .overrides
            .push(entry(Match::Keyword("series".into()), Some(q())));
        [by_exception, by_override, by_scope]
    }

    /// Which queries wait for the whole file list, one per kind of
    /// condition: each lets the torrent through with it, and only the
    /// others do without.
    #[test]
    fn what_waits_for_the_whole_file_list() {
        let f = infos(&[("some/a.mkv", 900 << 20), ("some/b.srt", 40_000)]);
        let core = Some(RuleRef::Core(CoreRule::Cs4a));
        for (query, waits) in [
            ("series", false),
            ("name:series", false),
            ("-name:zebra", false),
            ("name:series -name:zebra", false),
            ("path:some", false),
            ("ext:mkv", false),
            ("file:(ext:mkv size:>1MB)", false),
            ("file:(ext:mkv -path:zebra)", false),
            ("-discovered:>2020-01-01", false),
            ("private:no", false),
            ("size:>1MB", true),
            ("files:2", true),
            ("largest:>1MB", true),
            ("piece:<16MB", true),
            ("junk:<101", true),
            ("type:video", true),
            ("title:series", true),
            ("title:rolea", true),
            ("cat:video>10%", true),
            ("bytes:video>10%", true),
            ("-zebra", true),
            ("-\"zebra tail\"", true),
            ("-path:zebra", true),
            ("-zebr*", true),
            ("-ext:exe", true),
            ("-file:(ext:exe)", true),
            ("-res:2160p", true),
            ("-year:1901", true),
            ("-s:7", true),
            ("-group:zebra", true),
            ("series (zebra OR files:2)", true),
            ("-(zebra OR size:<1MB)", true),
        ] {
            assert_eq!(
                lodestar_filter::waits_for_files(&parse(query).unwrap()),
                waits,
                "{query}"
            );
            for e in releasing(query) {
                assert_ne!(judged(&e, &f, 1, 0), core, "{query}");
                let partial = judged(&e, &f, 1, lodestar_store::flags::FILES_PARTIAL);
                assert_eq!(partial == core, waits, "{query}");
                // A held name judged again has no list at all.
                let name = Item {
                    hashes: &[H],
                    name: "Series rolea lexa",
                    files: &[],
                    content_type: ContentType::Other,
                };
                let again = e.judge(&name, None, 1000).decision.map(|d| d.rule);
                if waits {
                    assert_eq!(again, core, "{query}");
                }
            }
        }
    }

    /// While an exception to a core rule waits, the torrent is under that
    /// rule's hold, the same one as with no exception, whatever your own
    /// rules and entries say. Once the list is whole, your rule decides.
    #[test]
    fn a_waiting_core_exception_leaves_the_core_hold() {
        let f = infos(&[("some/a.mkv", 900 << 20)]);
        let class = classify("Series rolea lexa", &f);
        let judged = |except: bool, allow: bool, flags: i64| {
            let [mut e, ..] = releasing("files:<9");
            e.packs = PackSwitches::default();
            if !except {
                e.exceptions = Vec::new();
            }
            e.rules = vec![UserRule {
                id: 1,
                query: parse("series").unwrap(),
                action: Action::Drop,
                enabled: true,
                shadow_until: None,
                unless: None,
            }]
            .into();
            if allow {
                e.allow.push(Allow {
                    id: 1,
                    query: parse("series").unwrap(),
                });
            }
            let facts = Facts {
                class: &class,
                size: 900 << 20,
                piece_len: 1 << 20,
                flags,
                discovered_at: 1000,
                now: 1000,
            };
            let item = Item {
                hashes: &[H],
                name: "Series rolea lexa",
                files: &f,
                content_type: class.content_type,
            };
            e.judge_classified(&item, Some(&facts), 1000).0.decision
        };
        let partial = lodestar_store::flags::FILES_PARTIAL;
        for allow in [false, true] {
            let held = judged(true, allow, partial);
            assert_eq!(held, judged(false, allow, partial));
            let d = held.unwrap();
            assert_eq!(
                (d.rule, d.action),
                (RuleRef::Core(CoreRule::Cs4a), Action::Quarantine)
            );
        }
        let whole = judged(true, false, 0).unwrap();
        assert_eq!((whole.rule, whole.action), (RuleRef::User(1), Action::Drop));
        assert_eq!(judged(true, true, 0), None);
    }

    /// A dropping list under a core exception that waits: nothing serves the
    /// torrent meanwhile. Once the list of files is whole, the list drops it
    /// by itself, before a fetch too, whether or not the exception applies.
    #[test]
    fn a_waiting_core_exception_leaves_the_lists_drop_for_later() {
        let f = infos(&[("some/a.mkv", 900 << 20)]);
        let judge = |query: &str, flags: i64| {
            let [mut e, ..] = releasing(query);
            e.packs = PackSwitches::default();
            e.set_list(
                Some(lodestar_filter::ListLayer {
                    id: 1,
                    action: Action::Drop,
                    hashes: std::sync::Arc::new(std::collections::HashSet::from([H])),
                }),
                1,
            );
            let by_hash = e.blocked_hash(&[H]).map(|d| (d.rule, d.action));
            assert_eq!(by_hash, Some((RuleRef::List(1), Action::Drop)));
            judged(&e, &f, 900 << 20, flags)
        };
        let partial = lodestar_store::flags::FILES_PARTIAL;
        let core = Some(RuleRef::Core(CoreRule::Cs4a));
        for query in ["files:<9", "files:>9"] {
            assert_eq!(judge(query, partial), core, "{query}");
        }
        assert_eq!(judge("files:<9", 0), Some(RuleRef::List(1)));
        assert_eq!(judge("files:>9", 0), core);
    }

    /// While an exception to one of your rules waits, the rule and those
    /// after it are both read, and the stronger applies.
    #[test]
    fn a_waiting_exception_to_your_rule_hides_no_stronger_one() {
        let f = infos(&[("some/a.mkv", 900 << 20)]);
        let class = classify("Series", &f);
        let decided = |actions: [Action; 2], except: Option<&str>, flags: i64| {
            let mut e = engine();
            e.packs = PackSwitches::default();
            e.rules = [1, 2]
                .map(|id| UserRule {
                    id,
                    query: parse("series").unwrap(),
                    action: actions[id as usize - 1],
                    enabled: true,
                    shadow_until: None,
                    unless: None,
                })
                .to_vec()
                .into();
            e.exceptions.extend(except.map(|q| Exception {
                id: 1,
                rule: RuleRef::User(1),
                what: Match::Query(parse(q).unwrap()),
            }));
            let facts = Facts {
                class: &class,
                size: 900 << 20,
                piece_len: 1 << 20,
                flags,
                discovered_at: 1000,
                now: 1000,
            };
            let item = Item {
                hashes: &[H],
                name: "Series",
                files: &f,
                content_type: class.content_type,
            };
            let d = e.judge(&item, Some(&facts), 1000).decision.unwrap();
            (d.rule, d.action)
        };
        let partial = lodestar_store::flags::FILES_PARTIAL;
        let (first, second) = (RuleRef::User(1), RuleRef::User(2));
        use Action::{Drop, Hide};
        // One the listed file matches, and one it doesn't.
        for q in ["files:<9", "files:>9"] {
            for (actions, by) in [([Hide, Drop], second), ([Drop, Hide], first)] {
                assert_eq!(decided(actions, Some(q), partial), (by, Drop), "{q}");
            }
        }
        // Nothing waits: the first that counts is the one that does.
        assert_eq!(decided([Hide, Drop], None, partial), (first, Hide));
        assert_eq!(
            decided([Hide, Drop], Some("series"), partial),
            (second, Drop)
        );
        assert_eq!(decided([Hide, Drop], Some("files:>9"), 0), (first, Hide));
        assert_eq!(decided([Drop, Hide], Some("files:<9"), 0), (second, Hide));
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(4000))]

        /// On part of its files, with Neutralize entries whose scopes wait
        /// and an exception to a core rule that may, the core holds a
        /// torrent at least as firmly as with any of them applied and the
        /// others absent, one an Is adult rule makes adult included. And
        /// with your rules and an exception to one, no partial judgment is
        /// milder than by the files listed so far, but for the core's
        /// hold while an exception to one of its rules waits.
        #[test]
        fn a_waiting_neutralize_entry_never_loosens_the_core(
            words in proptest::collection::vec(
                prop::sample::select(vec![
                    "lexa", "rolea", "documentary", "medical", "plain", "12 yo", "codex",
                    "rolea lexa",
                    // Past the rules' narrower window, within the wider one.
                    "plain plain plain plain plain plain plain plain",
                ]),
                2..7,
            ),
            path in proptest::collection::vec(
                prop::sample::select(vec!["lexa", "rolea", "plain", "plain", "plain"]), 1..3),
            // Not adult, detected as adult, or made adult by your rule.
            adult in 0..3,
            // A core rule with an exception, and what it reads.
            except in proptest::option::of((
                prop::sample::select(vec![CoreRule::Cs3a, CoreRule::Cs4a, CoreRule::Cs5a]),
                prop::sample::select(vec!["files:<9", "size:<9GB", "-path:plain", "plain"]),
            )),
            // One the listed file doesn't match, for each way of reading
            // the files.
            entries in proptest::collection::vec((
                prop::sample::select(vec!["lexa", "rolea", "documentary", "medical"]),
                prop::sample::select(vec![
                "files:<9", "size:<9GB", "-path:plain", "ext:nfo", "path:zebra", "zebra",
                "has:sample", "type:software", "file:(ext:nfo)", "-file:(ext:mkv)", "title:zebra",
                "(name:zebra OR ext:nfo)", "-(ext:mkv -zebra)",
            ])), 0..4),
            rule in prop::sample::select(vec![
                "medical -documentary", "documentary -medical", "plain -medical", "medical documentary",
            ]),
            // Your rule before that one, and an exception to it.
            weak in prop::sample::select(vec![
                lodestar_filter::Action::Flag,
                lodestar_filter::Action::Hide,
                lodestar_filter::Action::Quarantine,
            ]),
            mine in proptest::option::of(
                prop::sample::select(vec!["files:<9", "files:>9", "-path:plain", "plain"])),
            // A mark that splits a word in the earlier reading.
            marked in any::<bool>(),
            files in 0usize..2,
        ) {
            let mut name = format!("{} studiox", words.join(" "));
            if marked {
                name.push_str(" pl\u{2065}ain");
            }
            let mut f = infos(&[(&format!("{}.mkv", path.join(" ")), 900 << 20)]);
            f.truncate(files);
            let class = classify(&name, &f);
            let facts = Facts {
                class: &class,
                size: 1,
                piece_len: 1 << 20,
                flags: lodestar_store::flags::FILES_PARTIAL,
                discovered_at: 1000,
                now: 1000,
            };
            let item = Item {
                hashes: &[H],
                name: &name,
                files: &f,
                content_type: if adult == 1 { ContentType::Adult } else { class.content_type },
            };
            // Your rules, and no pack.
            let query = |q: &str| parse(q).unwrap();
            let judged = |entries: Vec<(&str, Option<&str>)>,
                          rules: &[(&str, lodestar_filter::Action)],
                          except: Vec<(RuleRef, &str)>| {
                let mut e = engine();
                e.load_rules(&lodestar_store::RuleSet {
                    rules: rules
                        .iter()
                        .zip(1..)
                        .map(|((q, action), id)| lodestar_store::RuleRow {
                            id,
                            query: (*q).into(),
                            action: action.code(),
                            enabled: true,
                            shadow_until: None,
                            unless_query: None,
                        })
                        .collect(),
                    ..Default::default()
                });
                if adult == 2 {
                    e.load_class_rules(&[(1, "studiox".into(), true)]);
                }
                e.exceptions.extend(except.into_iter().zip(1..).map(|((rule, q), id)| {
                    Exception {
                        id,
                        rule,
                        what: Match::Query(query(q)),
                    }
                }));
                for (id, (word, scope)) in entries.into_iter().enumerate() {
                    let mut o = keyword(word, Strength::Neutralize);
                    o.id = id as u32 + 1;
                    o.scope = scope.map(query);
                    e.overrides.push(o);
                }
                e.judge_classified(&item, Some(&facts), 1000).0.decision
            };
            // How firmly it's held: by the action, then by how long.
            let holds = |d: &Option<lodestar_filter::Decision>| {
                d.as_ref().map(|d| {
                    let lasts = matches!(d.rule, RuleRef::Core(r) if r.adult_only());
                    (d.action, adult > 0 && lasts)
                })
            };
            let waits = || entries.iter().map(|(w, q)| (*w, Some(*q))).collect();
            let except = except.map(|(rule, q)| (RuleRef::Core(rule), q));
            let waiting = judged(waits(), &[], except.into_iter().collect());
            // The exception that waits is applied or absent; one that
            // doesn't is what it is.
            let waits_on = except.is_some_and(|(_, q)| lodestar_filter::waits_for_files(&query(q)));
            let ways = if waits_on {
                [None, except.map(|(rule, _)| (rule, "studiox"))]
            } else {
                [except; 2]
            };
            for (applied, except) in (0..1 << entries.len())
                .flat_map(|n| ways.map(|w| (n, w)))
            {
                let some = entries
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| applied & (1 << i) != 0)
                    .map(|(_, (w, _))| (*w, None))
                    .collect();
                let some = judged(some, &[], except.into_iter().collect());
                prop_assert!(
                    holds(&waiting) >= holds(&some),
                    "{} / {:?} / {:b} / {:?}: {:?} {:?}", name, entries, applied, except, waiting, some
                );
            }
            // Never milder than by the files listed so far, your rules
            // included.
            let doc = lodestar_filter::Doc::new(&item, Some(&facts));
            let matches = |q: &str| doc.matches(&query(q), &[]);
            let rules = [("studiox", weak), (rule, lodestar_filter::Action::Drop)];
            let excepts: Vec<_> = except
                .into_iter()
                .chain(mine.map(|q| (RuleRef::User(1), q)))
                .collect();
            let so_far = judged(
                entries
                    .iter()
                    .filter(|(_, q)| matches(q))
                    .map(|(w, _)| (*w, None))
                    .collect(),
                &rules,
                excepts
                    .iter()
                    .filter(|(_, q)| matches(q))
                    .map(|(rule, _)| (*rule, "studiox"))
                    .collect(),
            );
            let waiting = judged(waits(), &rules, excepts.clone());
            let core = |d: &Option<lodestar_filter::Decision>| {
                d.as_ref().is_some_and(|d| matches!(d.rule, RuleRef::Core(_)))
            };
            let own = waits_on && core(&waiting) && !core(&so_far);
            prop_assert!(
                holds(&waiting) >= holds(&so_far) || own,
                "{} / {:?} / {} / {:?}: {:?} {:?}", name, entries, rule, excepts, waiting, so_far
            );
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(64))]

        /// `size:` is the size of the files that don't count as padding,
        /// whatever the torrent's stated size and flags say. With part of
        /// the file list, a query that reads it lets nothing through.
        #[test]
        fn size_is_the_content_files_own(
            files in proptest::collection::vec(
                (1u64..1 << 32, any::<bool>(), any::<bool>()),
                1..6,
            ),
            stated in 0u64..1 << 35,
        ) {
            let f: Vec<FileInfo> = files
                .iter()
                .enumerate()
                .map(|(i, &(size, claims, counts))| {
                    let mut f = FileInfo::new(vec![format!("f{i}.mkv")], size);
                    f.claims_padding = claims;
                    f.padding = claims && counts;
                    f
                })
                .collect();
            let own: u64 = f.iter().filter(|f| !f.padding).map(|f| f.size).sum();
            let core = Some(RuleRef::Core(CoreRule::Cs4a));
            prop_assume!(own > 0 && judged(&engine(), &f, stated, 0) == core);
            let partial = lodestar_store::flags::FILES_PARTIAL;
            for (query, matches) in [
                (format!("size:{own}"), true),
                (format!("size:>{own}"), false),
                (format!("-size:>{own}"), true),
                (format!("size:<{own}"), false),
            ] {
                for e in releasing(&query) {
                    let held = judged(&e, &f, stated, 0) == core;
                    prop_assert_eq!(held, !matches, "{}", query);
                    prop_assert_eq!(judged(&e, &f, stated, partial), core, "{}", query);
                }
            }
            // A query that doesn't read the size isn't affected.
            for e in releasing("series") {
                prop_assert_ne!(judged(&e, &f, stated, partial), core);
            }
        }
    }
}

/// A candidate's stated size is what your rules read, and one it
/// doesn't have, or only states, lets nothing through.
#[test]
fn a_candidates_size_holds_and_never_releases() {
    use lodestar_filter::reclassify::{Candidate, judge_candidate};
    const GB: u64 = 1 << 30;
    let core = RuleRef::Core(CoreRule::Cs4a);
    let judged = |e: &Engine, size| {
        let c = Candidate {
            hash: H,
            hash_v2: None,
            name: "Series rolea lexa",
            size,
            source_at: None,
        };
        let d = judge_candidate(e, c, 1000).verdict.decision;
        d.map(|d| d.rule)
    };
    let mut e = engine();
    for size in [None, Some(1), Some(50 * GB)] {
        assert_eq!(judged(&e, size), Some(core), "{size:?}");
    }
    let except = |q: &str| Exception {
        id: 1,
        rule: core,
        what: Match::Query(parse(q).unwrap()),
    };
    for q in ["size:<1GB", "size:>1GB", "-size:>1GB"] {
        e.exceptions = vec![except(q)];
        for size in [None, Some(1), Some(50 * GB)] {
            assert_eq!(judged(&e, size), Some(core), "{q} {size:?}");
        }
    }
    // Without the core's hold, a rule of yours reads the stated size.
    e.load_rules(&lodestar_store::RuleSet {
        exceptions: vec![lodestar_store::ExceptionRow {
            id: 1,
            rule: core.id(),
            kind: lodestar_filter::load::KIND_QUERY,
            value: b"series".to_vec(),
        }],
        rules: vec![lodestar_store::RuleRow {
            id: 1,
            query: "size:>20GB".into(),
            action: lodestar_filter::Action::Drop.code(),
            enabled: true,
            shadow_until: None,
            unless_query: None,
        }],
        ..Default::default()
    });
    assert_eq!(judged(&e, Some(50 * GB)), Some(RuleRef::User(1)));
    assert_eq!(judged(&e, Some(GB)), None);
}

/// Generated layouts with one flagged file, judged.
#[test]
fn generated_layouts_judged() {
    use lodestar_classify::payload::Layout;
    use lodestar_metainfo::{File, FileAttrs, FileHashes, TextEncoding};
    let mfile = |path: String, size: u64, attrs: FileAttrs| File {
        path: vec![path.into_bytes()],
        size,
        attrs,
        symlink_target: None,
        pieces_root: None,
        hashes: FileHashes::default(),
    };
    let mut e = engine();
    e.packs = PackSwitches::default();
    e.load_class_rules(&[(1, "type:video".into(), true)]);
    let name = format!("Some Title {SPREAD}");
    let mut seed: u64 = 0x5eed;
    let mut next = |n: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
        (seed >> 33) % n
    };
    for _ in 0..16 {
        let piece_len = 1u64 << (24 + next(5));
        let first = 1 + next(piece_len / 8);
        let word = ["one", "two", "three"][next(3) as usize];
        let ext = ["mp4", "mkv", "avi"][next(3) as usize];
        let files = [
            mfile("a.txt".into(), first, FileAttrs::empty()),
            mfile(
                format!("_____padding_file_{}_{word}.{ext}", next(100)),
                piece_len - first,
                FileAttrs::PADDING,
            ),
        ];
        let f = lodestar_classify::file_infos(
            &files,
            TextEncoding::UTF8,
            Layout::new(piece_len, false),
        );
        assert!(f[1].claims_padding && !f[1].padding);
        let class = classify(&name, &f);
        let facts = Facts {
            class: &class,
            size: piece_len,
            piece_len,
            flags: 0,
            discovered_at: 1000,
            now: 1000,
        };
        let item = Item {
            hashes: &[H],
            name: &name,
            files: &f,
            content_type: class.content_type,
        };
        let (v, adult) = e.judge_classified(&item, Some(&facts), 1000);
        assert_eq!(adult, Some(true));
        assert_eq!(
            v.decision.map(|d| d.rule),
            Some(RuleRef::Core(CoreRule::Cs5a)),
            "{piece_len} {first} {:?}",
            class.content_type
        );
    }
}

/// The filter's tables are seeded afresh as each is built: two engines
/// built alike, and one engine judging again, give the same verdicts,
/// shadow decisions included, over names and paths that meet the core,
/// the packs and your rules.
#[test]
fn verdicts_are_the_same_under_any_table_seed() {
    let build = || {
        let mut e = engine();
        for (id, q) in [
            (1, "cam | telesync"),
            (2, "\"alpha beta\""),
            (3, "gamma NEAR/3 delta"),
            (4, "kalo*"),
        ] {
            e.rules.push(UserRule {
                id,
                query: parse(q).unwrap(),
                action: Action::Hide,
                enabled: true,
                shadow_until: (id == 4).then_some(5000),
                unless: None,
            });
        }
        e.overrides = vec![keyword("omega", Strength::Override)].into();
        e
    };
    let (a, b) = (build(), build());
    let words = [
        "Movie",
        "2023",
        "CAM",
        "alpha",
        "beta",
        "gamma",
        "x",
        "delta",
        "kalos",
        "lexa",
        "rolea",
        "codex",
        "omega",
        "XXX",
        "1080p",
        "日本語",
    ];
    let mut judged = 0;
    for i in 0..words.len() {
        for j in 0..words.len() {
            for k in [0, 3, 7] {
                let name = format!(
                    "{} {} {}",
                    words[i],
                    words[j],
                    words[(i + j + k) % words.len()]
                );
                let path = format!("{} {}/{}.mkv", words[j], words[k], words[i]);
                let paths = [(&path[..], 2u64 << 30), ("extra.txt", 10)];
                let first = judge(&a, &name, &paths, 1000);
                assert_eq!(first, judge(&b, &name, &paths, 1000), "{name} / {path}");
                assert_eq!(first, judge(&a, &name, &paths, 1000), "{name} / {path}");
                judged += 1;
            }
        }
    }
    assert_eq!(judged, words.len() * words.len() * 3);
}
