//! Sources whose every find is adult (owner Q7, Sukebei;
//! `docs/decisions/2026-11-05-X-source-adult.md`).
//!
//! A plugin whose manifest says [`always_adult`] has every item it finds
//! classified Adult, as an Is adult correction makes it (§20.9): the
//! nearest adult kind, at full confidence. The signal is the source, never
//! an item's claims, so a feed can't turn it off, and it only ever makes
//! an item adult:
//! - **Stricter only.** Filtering judges detection's own reading *and* the
//!   adult one, and keeps the stricter verdict, as for an Is adult rule:
//!   the floor and the child-safety core first, then the Adult-only core
//!   (CS-5a and the rest) on the adult reading.
//! - **Every classification point.** The worker's prepare, the writer's
//!   re-judge and promotion, an unverified item's claims when stored and
//!   swept, and the background enrichment of a stored torrent all apply
//!   it, from the torrent's `sources` bitset, so a later clean name or a
//!   newer parser can't un-adult it. A torrent the DHT also found stays
//!   adult: any always-adult source is enough.
//! - **Your own Not adult correction wins.** It's your explicit act on one
//!   torrent. A Not adult *classification rule* doesn't: rules match many
//!   torrents, and the source is a stronger signal than a name pattern.
//!
//! [`always_adult`]: lodestar_sources::Manifest::always_adult

use lodestar_classify::Correction;
use lodestar_filter::memory::{self, Judgment};
use lodestar_filter::reclassify::rule_fix;
use lodestar_filter::{CoreRule, Engine, Facts, Item, RuleRef, Trail, Verdict};
use lodestar_sources::parse::JudgedCap;
use lodestar_store::SourceId;

use crate::readings::Other;

/// The registered sources whose manifests say `always_adult`, as a bitset
/// over [`SourceId`]s (the same form as a torrent's `sources`). Empty
/// when none is registered, which costs nothing anywhere.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct AdultSources(pub u64);

impl AdultSources {
    /// The always-adult ones among registered `(id, manifest)` pairs.
    pub fn of<'a>(
        registered: impl IntoIterator<Item = (SourceId, &'a lodestar_sources::Manifest)>,
    ) -> AdultSources {
        AdultSources(
            registered
                .into_iter()
                .filter(|(_, m)| m.always_adult)
                .fold(0, |bits, (id, _)| bits | bit(id)),
        )
    }

    pub fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// Any source in the bitset `sources` is always adult.
    pub fn any(self, sources: u64) -> bool {
        self.0 & sources != 0
    }

    pub fn has(self, source: SourceId) -> bool {
        self.any(bit(source))
    }

    /// The store's mark for these sources ([`lodestar_store::Store::set_adult_mark`]):
    /// a write or import commit they find marks the row for the backfill.
    pub fn store_mark(self) -> lodestar_store::AdultMark {
        lodestar_store::AdultMark {
            sources: self.0,
            content_type: lodestar_classify::ContentType::Adult.code(),
        }
    }
}

fn bit(source: SourceId) -> u64 {
    1u64.checked_shl(u32::from(source.get())).unwrap_or(0)
}

/// The correction a stored torrent is classified with: its own correction,
/// with Is adult added when one of its `sources` is always adult and you
/// haven't said Not adult.
pub fn correction(own: Correction, sources: u64, adult: AdultSources) -> Correction {
    lodestar_filter::reclassify::source_adult(own, sources, adult.0)
}

/// What filtering makes of an item an always-adult source found, and the
/// fix to store with it ([`lodestar_filter::reclassify::judge_source_adult`]).
/// Its other views (`other`) are judged the same way, and the heaviest
/// verdict stands ([`Other::heaviest`]).
pub fn judge(
    engine: &Engine,
    item: &Item<'_>,
    facts: &Facts<'_>,
    now: i64,
    other: &Other<'_>,
) -> (Verdict, Option<bool>) {
    let (v, fix) = lodestar_filter::reclassify::judge_source_adult(engine, item, facts, now);
    let v = other.heaviest(engine, item, v, |alt| {
        lodestar_filter::reclassify::judge_source_adult(engine, alt, facts, now).0
    });
    (v, fix)
}

/// [`judge`] when `adult`, else the engine's verdict with your
/// classification rules and what they change ([`rule_fix`]).
pub fn judge_maybe(
    engine: &Engine,
    item: &Item<'_>,
    facts: &Facts<'_>,
    adult: bool,
    now: i64,
    other: &Other<'_>,
) -> (Verdict, Option<bool>) {
    judge_kept(engine, item, facts, adult, now, None, other)
}

/// [`judge_maybe`], keeping what the judgment of `item` found above the
/// pack layer in `trail`, for the writer's second judgment of the commit
/// ([`Engine::judge_at_commit_reusing`]). What the rules change is
/// `item`'s; each view's verdict counts toward the heaviest one.
pub fn judge_kept(
    engine: &Engine,
    item: &Item<'_>,
    facts: &Facts<'_>,
    adult: bool,
    now: i64,
    trail: Option<&mut Trail>,
    other: &Other<'_>,
) -> (Verdict, Option<bool>) {
    let (v, fix) = judge_one(engine, item, facts, adult, now, trail);
    let v = other.heaviest(engine, item, v, |alt| {
        judge_one(engine, alt, facts, adult, now, None).0
    });
    (v, fix)
}

/// Why this node didn't judge a torrent in each of its readings. The main
/// node judges it in full.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TooHeavy {
    /// It weighs more than a torrent judged here may.
    Weight,
    /// Another reading passed the filter's budget this node reads it under.
    Budget,
    /// Judging it would have held more than its share of memory
    /// ([`lodestar_filter::memory`]).
    Memory,
}

/// [`judge_kept`] on a node with a `cap` on what a torrent with another
/// reading may weigh to be judged in full
/// ([`lodestar_sources::parse::Parses::judged_cap`]); `weighs` is what it
/// weighs with that reading.
///
/// `item` is judged as it's kept first, whatever it weighs, and a hold
/// there stands: the main node judges it in full anyway. Without one it's
/// judged in its other readings too, each under the budget that weight
/// leaves room for ([`JudgedCap::judged_under`]). One past the cap or its
/// budget is [`TooHeavy`], for the main node to judge in full. Never a
/// verdict without its other readings that lets the torrent through.
///
/// Every judgment under a cap has its share of memory. One that would hold
/// more gives no verdict at all, as it's kept or in another reading:
/// [`TooHeavy::Memory`].
#[allow(clippy::too_many_arguments)]
pub(crate) fn judge_within(
    engine: &Engine,
    item: &Item<'_>,
    facts: &Facts<'_>,
    adult: bool,
    now: i64,
    trail: Option<&mut Trail>,
    other: &Other<'_>,
    (weighs, cap): (usize, Option<JudgedCap>),
) -> Result<(Verdict, Option<bool>), TooHeavy> {
    let Some(cap) = cap else {
        return Ok(judge_kept(engine, item, facts, adult, now, trail, other));
    };
    let whole = |judged| match judged {
        Judgment::Whole(j) => Ok(j),
        Judgment::Stopped => Err(TooHeavy::Memory),
    };
    let (v, fix) = whole(memory::within(cap.share, || {
        judge_one(engine, item, facts, adult, now, trail)
    }))?;
    if !other.is_some() || holds(&v) {
        return Ok((v, fix));
    }
    let Some((scale, share)) = cap.judged_under(weighs) else {
        return Err(TooHeavy::Weight);
    };
    let v = other.heaviest_or(engine, item, v, |alt| {
        lodestar_filter::with_budget_scale(scale, || {
            let judged = memory::within(share, || judge_one(engine, alt, facts, adult, now, None));
            whole(judged).map(|(v, _)| v)
        })
    })?;
    // One not read whole is held as too large to judge, unless what was
    // read of another reading holds it more firmly. That mark is this
    // node's budget, not the torrent's.
    let unread = RuleRef::Core(CoreRule::Cs0a);
    if v.decision.as_ref().is_some_and(|d| d.rule == unread) {
        return Err(TooHeavy::Budget);
    }
    Ok((v, fix))
}

/// Whether `v` keeps the torrent back: a quarantine or a drop.
fn holds(v: &Verdict) -> bool {
    (v.decision.as_ref()).is_some_and(|d| d.action >= lodestar_filter::Action::Quarantine)
}

fn judge_one(
    engine: &Engine,
    item: &Item<'_>,
    facts: &Facts<'_>,
    adult: bool,
    now: i64,
    trail: Option<&mut Trail>,
) -> (Verdict, Option<bool>) {
    if adult {
        lodestar_filter::reclassify::judge_source_adult_with(engine, item, facts, now, trail)
    } else {
        let (v, says) = engine.judge_classified_with(item, Some(facts), now, false, trail);
        (v, rule_fix(says, facts.class))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_classify::{ContentType, FileInfo, classify};
    use lodestar_filter::{Action, Core, CsList, Lists, Switches, TermSet};

    /// The writer tests' terms: a role, a sexual term, a studio.
    const NAME: &str = "Studiox Rolea one two three four five six seven eight nine Lexa";

    fn id(n: u8) -> SourceId {
        SourceId::new(n).unwrap()
    }

    fn manifest(always_adult: bool) -> lodestar_sources::Manifest {
        lodestar_sources::Manifest {
            id: "m",
            name: "m",
            version: "1",
            kinds: &[],
            networks: &[],
            endpoints: &[],
            risk: lodestar_sources::Risk::Low,
            consent: lodestar_sources::Consent::None,
            default_priority: lodestar_sources::Priority::Normal,
            enabled_by_default: false,
            always_adult,
            finds_private: false,
        }
    }

    #[test]
    fn the_mask_holds_only_always_adult_sources() {
        let (a, n) = (manifest(true), manifest(false));
        let mask = AdultSources::of([(id(3), &a), (id(5), &n), (id(9), &a)]);
        assert_eq!(mask.0, (1 << 3) | (1 << 9));
        assert!(mask.has(id(3)) && mask.has(id(9)) && !mask.has(id(5)));
        assert!(mask.any((1 << 5) | (1 << 9)) && !mask.any(1 << 5));
        assert!(AdultSources::default().is_empty() && !mask.is_empty());
    }

    #[test]
    fn the_correction_adds_is_adult_but_never_overrides_yours() {
        let mask = AdultSources(1 << 4);
        let none = Correction::default();
        assert_eq!(correction(none, 1 << 4 | 1, mask).adult, Some(true));
        assert_eq!(correction(none, 1, mask).adult, None);
        let not_adult = Correction {
            adult: Some(false),
            not_junk: true,
        };
        assert_eq!(correction(not_adult, 1 << 4, mask), not_adult);
        let junk = Correction {
            adult: None,
            not_junk: true,
        };
        assert_eq!(
            correction(junk, 1 << 4, mask),
            Correction {
                adult: Some(true),
                not_junk: true
            }
        );
    }

    fn engine() -> Engine {
        let lists = Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        };
        Engine::new(Core::new(lists, CsList::default(), Switches::default()))
    }

    fn judged(e: &Engine, name: &str, files: &[FileInfo], adult: bool) -> (Verdict, Option<bool>) {
        let class = classify(name, files);
        let hashes = [[7u8; 20]];
        let item = Item {
            hashes: &hashes,
            name,
            files,
            content_type: class.content_type,
        };
        let facts = Facts {
            class: &class,
            size: files.iter().map(|f| f.size).sum(),
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        judge_maybe(e, &item, &facts, adult, 0, &Other::none())
    }

    #[test]
    fn a_clean_name_is_made_adult_and_judged_as_adult() {
        let e = engine();
        let files = [FileInfo::new(
            vec!["Holiday.2019.1080p.mkv".into()],
            4 << 30,
        )];
        let (v, fix) = judged(&e, "Holiday.2019.1080p", &files, false);
        assert_eq!((v.decision, fix), (None, None));
        let (v, fix) = judged(&e, "Holiday.2019.1080p", &files, true);
        assert_eq!((v.decision, fix), (None, Some(true)));
    }

    /// A torrent's other view is judged too, as the torrent is: what the
    /// core holds in it (here, as an always-adult source's find) holds the
    /// torrent, and a view too large to judge is held as too large.
    #[test]
    fn the_other_view_is_judged_too() {
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let kept = "Holiday.Caf\u{e9}";
        // The kept name's bytes read in the legacy encoding: a word only
        // the view holds.
        let read = gbk.decode(kept.as_bytes()).into_owned();
        let word = read.trim_start_matches("Holiday.Caf").to_owned();
        let mut store =
            lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default()).unwrap();
        store
            .add_rule(&word, Action::Hide.code(), None, None)
            .unwrap();
        let filter = crate::default_filter();
        let read = crate::StoreFilter::read(&store).unwrap();
        assert!(crate::load_filter(&filter, &read).is_empty());
        let e = filter.current();
        let files = [FileInfo::new(vec!["Holiday.mkv".into()], 4 << 30)];
        let class = classify(kept, &files);
        let hashes = [[7u8; 20]];
        let item = Item {
            hashes: &hashes,
            name: kept,
            files: &files,
            content_type: class.content_type,
        };
        let facts = Facts {
            class: &class,
            size: 4 << 30,
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let other = Other::of(kept, &files, Some(gbk));
        for adult in [false, true] {
            let (v, _) = judge_maybe(&e, &item, &facts, adult, 0, &Other::none());
            assert_eq!(v.decision, None, "clean as kept");
            let (v, _) = judge_maybe(&e, &item, &facts, adult, 0, &other);
            let d = v.decision.expect("held in its view");
            assert_eq!((d.rule, d.action), (RuleRef::User(1), Action::Hide));
        }
        let (v, _) = judge(&e, &item, &facts, 0, &other);
        assert_eq!(v.decision.map(|d| d.action), Some(Action::Hide));
    }

    /// Past a node's cap, a torrent with another reading keeps a hold on
    /// the one it's kept in, and is otherwise no verdict at all: what only
    /// its other reading holds is the main node's to find. Within the cap,
    /// without one, or with no other reading, it's judged in full.
    #[test]
    fn past_the_cap_a_torrent_is_held_or_not_judged() {
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let kept = "Holiday.Caf\u{e9}";
        let read = gbk.decode(kept.as_bytes()).into_owned();
        let word = read.trim_start_matches("Holiday.Caf").to_owned();
        let files = [FileInfo::new(vec!["Holiday.mkv".into()], 4 << 30)];
        let class = classify(kept, &files);
        let hashes = [[7u8; 20]];
        let item = Item {
            hashes: &hashes,
            name: kept,
            files: &files,
            content_type: class.content_type,
        };
        let facts = Facts {
            class: &class,
            size: 4 << 30,
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let some = Other::of(kept, &files, Some(gbk));
        let (hide, hold, drop) = (Action::Hide, Action::Quarantine, Action::Drop);
        for (query, action, past) in [
            (word.as_str(), hide, Err(TooHeavy::Weight)),
            (word.as_str(), hold, Err(TooHeavy::Weight)),
            (word.as_str(), drop, Err(TooHeavy::Weight)),
            // A mark isn't a hold: the other reading could hold it.
            ("holiday", hide, Err(TooHeavy::Weight)),
            ("holiday", hold, Ok(Some(hold))),
            ("holiday", drop, Ok(Some(drop))),
        ] {
            let mut store =
                lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default())
                    .unwrap();
            store.add_rule(query, action.code(), None, None).unwrap();
            let filter = crate::default_filter();
            let read = crate::StoreFilter::read(&store).unwrap();
            assert!(crate::load_filter(&filter, &read).is_empty());
            let e = filter.current();
            let within = |other: &Other<'_>, weighs, cap: Option<usize>| {
                judge_within(
                    &e,
                    &item,
                    &facts,
                    false,
                    0,
                    None,
                    other,
                    (
                        weighs,
                        cap.map(|most| JudgedCap {
                            most,
                            twice: 0,
                            ..JudgedCap::WORKER
                        }),
                    ),
                )
                .map(|(v, _)| v.decision.map(|d| d.action))
            };
            assert_eq!(within(&some, 10, None), Ok(Some(action)), "{query}");
            assert_eq!(within(&some, 10, Some(10)), Ok(Some(action)), "{query}");
            assert_eq!(within(&some, 10, Some(9)), past, "{query}: {action:?}");
            let as_kept = (query == "holiday").then_some(action);
            assert_eq!(within(&Other::none(), 10, Some(9)), Ok(as_kept), "{query}");
        }
    }

    /// A judgment stopped by its share of memory gives no verdict, whatever
    /// it would have been: neither clean nor a hold, as the torrent is kept
    /// or in its other reading. The main node's verdict is the same whether
    /// or not a worker tried first.
    #[test]
    fn stopped_by_its_share_a_judgment_is_no_verdict() {
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let kept = "Holiday.Caf\u{e9}";
        let read = gbk.decode(kept.as_bytes()).into_owned();
        let word = read.trim_start_matches("Holiday.Caf").to_owned();
        let files = [FileInfo::new(vec!["Holiday.mkv".into()], 4 << 30)];
        let class = classify(kept, &files);
        let hashes = [[7u8; 20]];
        let item = Item {
            hashes: &hashes,
            name: kept,
            files: &files,
            content_type: class.content_type,
        };
        let facts = Facts {
            class: &class,
            size: 4 << 30,
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let (one, two) = (Other::none(), Other::of(kept, &files, Some(gbk)));
        // Nothing for either judgment, or only for the first.
        let nothing = JudgedCap {
            share: 1,
            share_twice: 1,
            ..JudgedCap::WORKER
        };
        let first = JudgedCap {
            share_twice: 1,
            ..JudgedCap::WORKER
        };
        for query in ["elsewhere", "holiday", &word] {
            for action in [Action::Hide, Action::Quarantine, Action::Drop] {
                let mut store =
                    lodestar_store::Store::open_in_memory(lodestar_store::StoreConfig::default())
                        .unwrap();
                store.add_rule(query, action.code(), None, None).unwrap();
                let filter = crate::default_filter();
                let rules = crate::StoreFilter::read(&store).unwrap();
                assert!(crate::load_filter(&filter, &rules).is_empty());
                let e = filter.current();
                for adult in [false, true] {
                    let within = |other: &Other<'_>, cap| {
                        judge_within(&e, &item, &facts, adult, 0, None, other, (10, cap))
                    };
                    let main = |other| within(other, None).unwrap();
                    let alone = std::thread::scope(|s| {
                        let main = s.spawn(|| [&one, &two].map(main));
                        main.join().unwrap()
                    });
                    for other in [&one, &two] {
                        assert_eq!(within(other, Some(nothing)), Err(TooHeavy::Memory));
                    }
                    let kept = main(&one).0;
                    let outcome = if holds(&kept) {
                        Ok(main(&one))
                    } else {
                        Err(TooHeavy::Memory)
                    };
                    assert_eq!(within(&two, Some(first)), outcome, "{query}");
                    assert_eq!([&one, &two].map(main), alone, "{query}");
                }
            }
        }
    }

    /// Within the cap, a reading past the budget the torrent's weight leaves
    /// room for is left to the main node too: never held as too large to
    /// judge, never passed unread. A larger budget reads it, and so does
    /// the main node.
    #[test]
    fn a_reading_past_its_budget_is_not_judged() {
        let gbk = lodestar_metainfo::TextEncoding::for_label(b"gbk").unwrap();
        let kept = "Holiday.Caf\u{e9}";
        let e = engine();
        let hashes = [[7u8; 20]];
        // Files whose read costs over the budget in the other reading only.
        let files: Vec<FileInfo> = (0..3_500)
            .map(|i| FileInfo::new(vec![format!("{i:05} {}", "\u{e9}t\u{e9} ".repeat(9))], 1))
            .collect();
        let other = Other::of(kept, &files, Some(gbk));
        let class = classify(kept, &files);
        let item = Item {
            hashes: &hashes,
            name: kept,
            files: &files,
            content_type: class.content_type,
        };
        let facts = Facts {
            class: &class,
            size: 1,
            piece_len: 0,
            flags: 0,
            discovered_at: 0,
            now: 0,
        };
        let within = |cap| {
            judge_within(&e, &item, &facts, false, 0, None, &other, (10, cap))
                .map(|(v, _)| v.decision.map(|d| d.action))
        };
        assert_eq!(within(None), Ok(None));
        let once = JudgedCap {
            most: 10,
            twice: 9,
            ..JudgedCap::WORKER
        };
        assert_eq!(within(Some(once)), Err(TooHeavy::Budget));
        let twice = JudgedCap {
            most: 10,
            twice: 10,
            ..JudgedCap::WORKER
        };
        assert_eq!(within(Some(twice)), Ok(None));
    }

    #[test]
    fn the_adult_only_core_applies_to_the_adult_reading() {
        // CS-5a checks only adult items: the same name from a non-adult
        // source isn't adult, so it isn't held.
        let e = engine();
        let files = [FileInfo::new(vec![format!("{NAME}.mp4")], 900 << 20)];
        assert_ne!(classify(NAME, &files).content_type, ContentType::Adult);
        assert_eq!(judged(&e, NAME, &files, false).0.decision, None);
        let (v, fix) = judged(&e, NAME, &files, true);
        let d = v.decision.expect("held on the adult reading");
        assert_eq!(d.rule, RuleRef::Core(CoreRule::Cs5a));
        assert_eq!(d.action, Action::Quarantine);
        assert_eq!(fix, Some(true));
    }

    #[test]
    fn a_not_adult_rule_never_un_adults_it() {
        let mut e = engine();
        e.load_class_rules(&[(1, "holiday".into(), false)]);
        let files = [FileInfo::new(
            vec!["Holiday.2019.1080p.mkv".into()],
            4 << 30,
        )];
        let (_, fix) = judged(&e, "Holiday.2019.1080p", &files, true);
        assert_eq!(fix, Some(true));
    }
}
