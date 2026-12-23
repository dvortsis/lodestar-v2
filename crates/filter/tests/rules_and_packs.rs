//! Your rules and the pack and list layer (§20.1, §20.6, §20.12;
//! docs/decisions/2026-12-05-X-apifeat01-fix.md): the first of your rules
//! that matches is combined with what the packs and subscribed lists
//! decide, and the stronger action applies. Your rule's decision is the
//! one shown on a tie. An exception to one pack or list lifts that one
//! only.

use lodestar_classify::{FileInfo, classify};
use lodestar_filter::{
    Action, Core, CsList, Engine, Exception, Facts, Item, ListLayer, Lists, Match, Pack,
    PackSwitches, RuleRef, Switches, TermSet, UserRule,
};
use lodestar_search::parse;
use proptest::prelude::*;

/// Names with nothing of the core's, each with its one file: plain ones,
/// and ones the packs decide on (a site advert, a double extension, an
/// unauthorised copy's naming).
const ITEMS: &[(&str, &str)] = &[
    ("Some Movie 2019 1080p", "Some.Movie.2019.mkv"),
    ("Some Movie 2019 1080p", "Some.Movie.2019.mp4.exe"),
    (
        "www.example-site.com - Some Movie 2019",
        "Some.Movie.2019.mkv",
    ),
    ("Some Movie 2019 CAM x264", "Some.Movie.2019.mkv"),
    ("Other Show S01E01 720p", "Other.Show.S01E01.mp4.exe"),
    ("www.example-site.com - Other Show S01E01", "Other.Show.mkv"),
    ("Other Show S01E01 HDCAM", "Other.Show.mkv"),
];

/// Words your rule can be built on: some in every name, some in a few,
/// one in none.
const WORDS: &[&str] = &["movie", "show", "2019", "1080p", "cam", "absentword"];

const ACTIONS: [Action; 5] = [
    Action::Flag,
    Action::Demote,
    Action::Hide,
    Action::Quarantine,
    Action::Drop,
];

const LISTED: [u8; 20] = [7; 20];
const RULE: u32 = 9;

fn engine(packs: &[Pack]) -> Engine {
    let lists = Lists {
        sexual: TermSet::of(&["lexa"]),
        child_roles: TermSet::of(&["rolea"]),
        codes: TermSet::of(&["codex"]),
    };
    let mut e = Engine::new(Core::new(lists, CsList::default(), Switches::default()));
    e.packs = PackSwitches {
        on: packs.iter().copied().collect(),
        ..PackSwitches::default()
    };
    e
}

fn rule(word: &str, action: Action) -> UserRule {
    UserRule {
        id: RULE,
        query: parse(word).unwrap(),
        action,
        enabled: true,
        shadow_until: None,
        unless: None,
    }
}

fn list(action: Action) -> ListLayer {
    ListLayer {
        id: 3,
        action,
        hashes: std::sync::Arc::new([LISTED].into_iter().collect()),
    }
}

/// The decision for one of [`ITEMS`] under `hash`.
fn judge(e: &Engine, (name, file): (&str, &str), hash: [u8; 20]) -> Option<(RuleRef, Action)> {
    let f = vec![FileInfo::new(vec![file.to_owned()], 900 << 20)];
    let class = classify(name, &f);
    let facts = Facts {
        class: &class,
        size: 900 << 20,
        piece_len: 1 << 20,
        flags: 0,
        discovered_at: 1000,
        now: 1000,
    };
    let hashes = [hash];
    let item = Item {
        hashes: &hashes,
        name,
        files: &f,
        content_type: class.content_type,
    };
    e.judge_classified(&item, Some(&facts), 1000)
        .0
        .decision
        .map(|d| (d.rule, d.action))
}

/// Whether a one-word rule meets this item (its words, as the rule
/// reads them).
fn meets(word: &str, (name, file): (&str, &str)) -> bool {
    let words = |s: &str| {
        s.to_lowercase()
            .split(|c: char| !c.is_alphanumeric())
            .any(|w| w == word)
    };
    words(name) || words(file)
}

fn rank(d: Option<(RuleRef, Action)>) -> Option<Action> {
    d.map(|d| d.1)
}

/// The packs on in a case, from a bit per pack.
fn packs_of(bits: u8) -> Vec<Pack> {
    Pack::ALL
        .into_iter()
        .enumerate()
        .filter(|(i, _)| bits & (1 << i) != 0)
        .map(|(_, p)| p)
        .collect()
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(256))]

    /// Adding a rule of yours never lowers a verdict below what the
    /// packs and lists give the same torrent; where it matches, the
    /// stronger of its action and theirs applies, and on a tie it's
    /// yours that is shown.
    #[test]
    fn your_rule_is_combined_with_the_packs_and_lists(
        item in 0..ITEMS.len(),
        word in 0..WORDS.len(),
        action in 0..ACTIONS.len(),
        bits in 0u8..64,
        listed in proptest::option::of(0..ACTIONS.len()),
    ) {
        let item = ITEMS[item];
        let (word, action) = (WORDS[word], ACTIONS[action]);
        let mut without = engine(&packs_of(bits));
        let hash = match listed {
            Some(a) => {
                without.lists.push(list(ACTIONS[a]));
                LISTED
            }
            None => [1; 20],
        };
        let mut with = engine(&packs_of(bits));
        with.lists.clone_from(&without.lists);
        with.rules.push(rule(word, action));
        let base = judge(&without, item, hash);
        let got = judge(&with, item, hash);
        prop_assert!(rank(got) >= rank(base), "{got:?} below {base:?}");
        if meets(word, item) {
            let want = if base.is_some_and(|b| b.1 > action) {
                base
            } else {
                Some((RuleRef::User(RULE), action))
            };
            prop_assert_eq!(got, want);
        } else {
            prop_assert_eq!(got, base);
        }
    }
}

/// The cases above reach a pack action stronger than a light rule's, and
/// one lighter than a heavy rule's.
#[test]
fn the_items_reach_every_side_of_the_comparison() {
    let e = engine(&Pack::ALL);
    let decided: Vec<_> = ITEMS
        .iter()
        .filter_map(|i| rank(judge(&e, *i, [1; 20])))
        .collect();
    assert!(decided.iter().any(|a| *a > Action::Demote), "{decided:?}");
    assert!(decided.iter().any(|a| *a < Action::Hide), "{decided:?}");
    assert!(ITEMS.iter().any(|i| judge(&e, *i, [1; 20]).is_none()));
}

/// A rule of yours stronger than every pack and list decides alone.
#[test]
fn a_rule_stronger_than_the_packs_decides() {
    let mut e = engine(&Pack::ALL);
    e.lists.push(list(Action::Hide));
    e.rules.push(rule("movie", Action::Drop));
    for item in ITEMS.iter().filter(|i| meets("movie", **i)) {
        assert_eq!(
            judge(&e, *item, LISTED),
            Some((RuleRef::User(RULE), Action::Drop)),
            "{item:?}"
        );
    }
}

/// A stand-in rule before your matching rule holds the stronger action
/// and yields a tie to the pack layer, as it never pre-empts it: a pack
/// rule as strong as the stand-in's action is judged and shown.
#[test]
fn a_stand_in_yields_a_tie_to_the_packs() {
    let item = ("Some Movie 2019 1080p", "Some.Movie.2019.mp4.exe");
    let packs = judge(&engine(&Pack::ALL), item, [1; 20]).expect("a pack decides");
    assert!(matches!(packs.0, RuleRef::Pack(_)));
    let mut e = engine(&Pack::ALL);
    e.rules.push(UserRule {
        id: 5,
        ..rule("movie", packs.1)
    });
    e.rules.push(rule("movie", Action::Flag));
    e.stand_ins = vec![5];
    assert_eq!(judge(&e, item, [1; 20]), Some(packs));
}

/// The first of your rules that matches is the one combined with the
/// packs: a later, heavier rule that also matches doesn't apply.
#[test]
fn the_first_of_your_rules_that_matches_counts() {
    let mut e = engine(&[]);
    e.rules.push(rule("movie", Action::Flag));
    e.rules.push(UserRule {
        id: RULE + 1,
        ..rule("2019", Action::Drop)
    });
    let item = ITEMS[0];
    assert_eq!(
        judge(&e, item, [1; 20]),
        Some((RuleRef::User(RULE), Action::Flag))
    );
}

/// An exception to one list lifts that list only: your rule's action
/// still applies, and so does another list that has the torrent.
#[test]
fn an_exception_to_one_list_lifts_that_list_only() {
    let mut e = engine(&[]);
    e.rules.push(rule("movie", Action::Flag));
    e.lists.push(list(Action::Drop));
    let item = ITEMS[0];
    assert_eq!(
        judge(&e, item, LISTED),
        Some((RuleRef::List(3), Action::Drop))
    );
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::List(3),
        what: Match::Hashes(vec![LISTED]),
    });
    assert_eq!(
        judge(&e, item, LISTED),
        Some((RuleRef::User(RULE), Action::Flag))
    );
    e.lists.push(ListLayer {
        id: 4,
        ..list(Action::Hide)
    });
    assert_eq!(
        judge(&e, item, LISTED),
        Some((RuleRef::List(4), Action::Hide))
    );
}

/// An exception to one pack lifts that pack only, and your rule's
/// action still applies.
#[test]
fn an_exception_to_one_pack_lifts_that_pack_only() {
    let item = ITEMS[1];
    let mut e = engine(&Pack::ALL);
    let packs = judge(&e, item, [1; 20]).expect("a pack decides");
    let RuleRef::Pack(by) = packs.0 else {
        panic!("{packs:?}")
    };
    assert!(packs.1 > Action::Flag);
    e.rules.push(rule("movie", Action::Flag));
    assert_eq!(judge(&e, item, [1; 20]), Some(packs));
    e.exceptions.push(Exception {
        id: 1,
        rule: RuleRef::Pack(by),
        what: Match::Hashes(vec![[1; 20]]),
    });
    // What the other packs give with that one excepted, without your
    // rule: the stronger of that and your rule's flag applies.
    let mut others = engine(&Pack::ALL);
    others.exceptions.clone_from(&e.exceptions);
    let want = match judge(&others, item, [1; 20]) {
        Some(d) if d.1 > Action::Flag => d,
        _ => (RuleRef::User(RULE), Action::Flag),
    };
    assert_ne!(want.0, RuleRef::Pack(by));
    assert_eq!(judge(&e, item, [1; 20]), Some(want));
}

/// The writer's second judgment from the first one's trail agrees with
/// a full judgment where one of your rules matched: the pack layer's
/// decisions are set beside your rule's, and SP-3 and SP-4 judged with
/// what the commit knows.
#[test]
fn the_judgment_at_commit_from_the_trail_combines_the_same() {
    use lodestar_filter::spam_sigs::Original;
    use lodestar_filter::{PackRule, Trail, flood::Level, packs::sp4::AtCommit};
    let ats = [
        AtCommit::default(),
        AtCommit {
            flood: Some(Level::Demote),
            clone_of: Some(Original {
                rule: PackRule::Sp2,
                action: Action::Hide,
            }),
            also_clone_of: None,
        },
    ];
    for action in ACTIONS {
        let mut e = engine(&Pack::ALL);
        e.rules.push(rule("movie", action));
        e.rules.push(UserRule {
            id: RULE + 1,
            ..rule("show", action)
        });
        for (name, file) in ITEMS {
            let f = vec![FileInfo::new(vec![file.to_string()], 900 << 20)];
            let class = classify(name, &f);
            let facts = Facts {
                class: &class,
                size: 900 << 20,
                piece_len: 1 << 20,
                flags: 0,
                discovered_at: 1000,
                now: 1000,
            };
            let hashes = [[1; 20]];
            let item = Item {
                hashes: &hashes,
                name,
                files: &f,
                content_type: class.content_type,
            };
            for adult in [false, true] {
                let mut trail = Trail::default();
                e.judge_classified_with(&item, Some(&facts), 1000, adult, Some(&mut trail));
                for at in ats {
                    let full = e.judge_at_commit(&item, &facts, 1000, at, adult);
                    let kept = e.judge_at_commit_reusing(&trail, &item, &facts, 1000, at, adult);
                    assert_eq!(
                        (&kept.decision, &kept.shadow),
                        (&full.decision, &full.shadow),
                        "{action:?} {name} {adult} {at:?}"
                    );
                    let mine = full.decision.as_ref().map(|d| d.action);
                    if meets("movie", (name, file)) || meets("show", (name, file)) {
                        assert!(mine >= Some(action), "{action:?} {name}");
                    }
                }
            }
        }
    }
}
