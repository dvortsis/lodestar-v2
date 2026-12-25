//! A torrent's other readings (`lodestar_metainfo::other_readings`),
//! judged beside its kept text: every judgment of a torrent's name and
//! files also judges its other views, with the same hashes, facts and
//! classification, and the heaviest verdict stands. A torrent with a
//! legacy encoding has one view, in it; a torrent with none recorded and
//! text that isn't plain ASCII has one view per [`CANDIDATES`] encoding.
//! Views are built one at a time, each judged, then dropped. A view is
//! judged under [`crate::VIEW_BUDGET_SCALE`] times the filter's budget;
//! past that, or past [`VIEW_MEMORY`], it's held as too large to judge, as
//! the filter holds a torrent past its own budget.

use std::hash::{BuildHasher, Hash, Hasher};

use lodestar_classify::FileInfo;
use lodestar_metainfo::{TextEncoding, other_readings};

use crate::{Engine, Item, Verdict};

/// A view's budget: [`crate::VIEW_BUDGET_SCALE`] times the filter's.
const VIEW_BUDGET: u64 = crate::BUDGET * crate::VIEW_BUDGET_SCALE;

/// The most memory one view may take: its text, and each file's and
/// segment's own allocation ([`FILE_HEAP`], [`SEGMENT_HEAP`]).
pub const VIEW_MEMORY: usize = 128 << 20;

/// What a view's file and its path segment take besides their text.
const FILE_HEAP: usize = std::mem::size_of::<FileInfo>() + 16;
const SEGMENT_HEAP: usize = std::mem::size_of::<String>() + 16;

/// The least the filter's read charges each file, and each path segment,
/// against its budget (`normalize`'s costs; `the_least_cost_is_the_filters`
/// holds them to it).
const FILE_COST: u64 = crate::normalize::FILE_UNITS;
const SEGMENT_COST: u64 = 8;

/// The legacy encodings a torrent with none recorded is read in (runner
/// call).
pub const CANDIDATES: [&str; 6] = [
    "GBK",
    "Big5",
    "Shift_JIS",
    "EUC-JP",
    "EUC-KR",
    "windows-1252",
];

#[derive(Debug, Clone, PartialEq, Eq)]
enum Plan {
    /// No field has another reading.
    One,
    /// The encodings its views are read in.
    Read(Vec<TextEncoding>),
    /// Too large to judge, known ahead of building any view.
    TooLarge,
}

/// A torrent's other views, built one at a time as they're judged.
#[derive(Debug, Clone)]
pub struct Other<'a> {
    name: &'a str,
    files: &'a [FileInfo],
    plan: Plan,
}

/// A view went past [`VIEW_MEMORY`] while it was built.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ViewTooLarge;

impl<'a> Other<'a> {
    /// The other views of a torrent named `name` with `files`: in its
    /// legacy encoding `legacy`, or, where it has none recorded (`None`),
    /// in each [`CANDIDATES`] encoding. Nothing is built here.
    pub fn of(name: &'a str, files: &'a [FileInfo], legacy: Option<TextEncoding>) -> Other<'a> {
        let plan = Other::plan(name, files, legacy);
        Other { name, files, plan }
    }

    /// No other view.
    pub fn none() -> Other<'static> {
        Other {
            name: "",
            files: &[],
            plan: Plan::One,
        }
    }

    fn plan(name: &str, files: &[FileInfo], legacy: Option<TextEncoding>) -> Plan {
        let ascii = || name.is_ascii() && files.iter().flat_map(|f| &f.path).all(|s| s.is_ascii());
        let encodings: Vec<TextEncoding> = match legacy {
            Some(TextEncoding::UTF8) => return Plan::One,
            Some(l) if l.encoding().is_ascii_compatible() && ascii() => return Plan::One,
            Some(l) => vec![l],
            None if ascii() => return Plan::One,
            None => CANDIDATES
                .iter()
                .filter_map(|c| TextEncoding::for_label(c.as_bytes()))
                .collect(),
        };
        // Past the view's budget or memory ahead of reading any text, as
        // the core counts a file list: nothing is built.
        let segments: u64 = files.iter().map(|f| f.path.len() as u64).sum();
        let least = (files.len() as u64)
            .saturating_mul(FILE_COST)
            .saturating_add(segments.saturating_mul(SEGMENT_COST));
        if least > VIEW_BUDGET || heap(files) > VIEW_MEMORY {
            return Plan::TooLarge;
        }
        Plan::Read(encodings)
    }

    /// Whether the torrent may have another reading to judge.
    pub fn is_some(&self) -> bool {
        self.plan != Plan::One
    }

    /// Calls `f` with each view's name and files, one view at a time,
    /// each distinct view once. Stops with [`ViewTooLarge`] where one is
    /// too large to judge.
    pub fn each_view(&self, mut f: impl FnMut(&str, &[FileInfo])) -> Result<(), ViewTooLarge> {
        let encodings = match &self.plan {
            Plan::One => return Ok(()),
            Plan::TooLarge => return Err(ViewTooLarge),
            Plan::Read(e) => e,
        };
        let text_cap = VIEW_MEMORY.saturating_sub(heap(self.files));
        let cap = text_cap.min(VIEW_BUDGET as usize);
        // Views that come out the same are judged once: compared by a hash
        // keyed afresh for each torrent.
        let keys = std::collections::hash_map::RandomState::new();
        let mut seen: Vec<u64> = Vec::new();
        for &l in encodings {
            let paths = self.files.iter().map(|f| f.path.iter().map(String::as_str));
            let v = match other_readings(self.name, paths, l, cap) {
                Ok(None) => continue,
                Ok(Some(v)) => v,
                Err(_) => return Err(ViewTooLarge),
            };
            let mut h = keys.build_hasher();
            v.name.hash(&mut h);
            v.paths.hash(&mut h);
            let key = h.finish();
            if seen.contains(&key) {
                continue;
            }
            seen.push(key);
            let files: Vec<FileInfo> = self
                .files
                .iter()
                .zip(v.paths)
                .map(|(f, path)| FileInfo {
                    path,
                    size: f.size,
                    padding: f.padding,
                    claims_padding: f.claims_padding,
                })
                .collect();
            f(&v.name, &files);
        }
        Ok(())
    }

    /// `v`, the verdict on `item`, and the verdicts `judge` gives on each
    /// view (`item` with the view's name and files), judged under the
    /// view's budget: the heaviest. A view too large to judge is held as
    /// too large to judge ([`Engine::unjudgeable`]). The locked floor's
    /// drop is final: no view is judged.
    pub fn heaviest(
        &self,
        engine: &Engine,
        item: &Item<'_>,
        v: Verdict,
        mut judge: impl FnMut(&Item<'_>) -> Verdict,
    ) -> Verdict {
        let judged = self.heaviest_or(engine, item, v, |view| {
            Ok::<_, std::convert::Infallible>(judge(view))
        });
        match judged {
            Ok(v) => v,
            Err(never) => match never {},
        }
    }

    /// [`Other::heaviest`] with a `judge` that may give no verdict: the
    /// first time it does, that's the outcome, and no other view is judged.
    pub fn heaviest_or<E>(
        &self,
        engine: &Engine,
        item: &Item<'_>,
        v: Verdict,
        mut judge: impl FnMut(&Item<'_>) -> Result<Verdict, E>,
    ) -> Result<Verdict, E> {
        if floor_drop(&v) {
            return Ok(v);
        }
        let mut so_far = Ok(v);
        let r = self.each_view(|name, files| {
            let Ok(v) = &mut so_far else {
                return;
            };
            let other = crate::with_budget_scale(crate::VIEW_BUDGET_SCALE, || {
                judge(&Item {
                    name,
                    files,
                    ..*item
                })
            });
            match other {
                Ok(other) => *v = crate::engine::stricter(std::mem::take(v), other),
                Err(e) => so_far = Err(e),
            }
        });
        let v = so_far?;
        Ok(match r {
            Ok(()) => v,
            Err(ViewTooLarge) => crate::engine::stricter(
                v,
                Verdict {
                    decision: Some(engine.unjudgeable()),
                    shadow: Vec::new(),
                },
            ),
        })
    }
}

/// A name held only as bytes, `raw` (an import candidate's), whose kept
/// reading `kept` (the bytes read as UTF-8, U+FFFD for what isn't) has
/// verdict `v`. Where the bytes aren't UTF-8, each [`CANDIDATES`]
/// encoding's reading of them is a name too; each name's views
/// ([`Other`], with no files) are judged as well. Each is judged by
/// `judge` under the view's budget, and the heaviest verdict stands; a view
/// too large to judge is held as too large to judge
/// ([`Engine::unjudgeable`]). The locked floor's drop is final: no view is
/// judged.
pub fn heaviest_of_bytes(
    engine: &Engine,
    raw: &[u8],
    kept: &str,
    v: Verdict,
    mut judge: impl FnMut(&str) -> Verdict,
) -> Verdict {
    if floor_drop(&v) {
        return v;
    }
    let mut names: Vec<String> = Vec::new();
    if std::str::from_utf8(raw).is_err() {
        for e in CANDIDATES
            .iter()
            .filter_map(|c| TextEncoding::for_label(c.as_bytes()))
        {
            let n = e.decode(raw).into_owned();
            if n != kept && !names.contains(&n) {
                names.push(n);
            }
        }
    }
    let mut judge = |n: &str| crate::with_budget_scale(crate::VIEW_BUDGET_SCALE, || judge(n));
    let mut v = Some(v);
    for n in &names {
        let other = judge(n);
        v = v.take().map(|v| crate::engine::stricter(v, other));
    }
    let mut too_large = false;
    for n in std::iter::once(kept).chain(names.iter().map(String::as_str)) {
        let r = Other::of(n, &[], None).each_view(|alt, _| {
            let other = judge(alt);
            v = v.take().map(|v| crate::engine::stricter(v, other));
        });
        too_large |= r.is_err();
    }
    let v = v.unwrap_or_default();
    if too_large {
        crate::engine::stricter(
            v,
            Verdict {
                decision: Some(engine.unjudgeable()),
                shadow: Vec::new(),
            },
        )
    } else {
        v
    }
}

/// Whether `v` is the locked floor's drop: final, so no view is judged.
fn floor_drop(v: &Verdict) -> bool {
    v.decision.as_ref().is_some_and(|d| {
        d.action == crate::Action::Drop && matches!(d.rule, crate::RuleRef::Core(r) if r.locked())
    })
}

/// What `files` take besides their text, as a view holds them.
fn heap(files: &[FileInfo]) -> usize {
    let segments: usize = files.iter().map(|f| f.path.len()).sum();
    files
        .len()
        .saturating_mul(FILE_HEAP)
        .saturating_add(segments.saturating_mul(SEGMENT_HEAP))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Action, Core, CsList, Lists, Switches, TermSet};
    use lodestar_classify::ContentType;

    fn enc(label: &str) -> TextEncoding {
        TextEncoding::for_label(label.as_bytes()).unwrap()
    }

    fn engine() -> Engine {
        let lists = Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        };
        Engine::new(Core::new(lists, CsList::default(), Switches::default()))
    }

    fn views(o: &Other<'_>) -> Result<Vec<(String, Vec<FileInfo>)>, ViewTooLarge> {
        let mut out = Vec::new();
        o.each_view(|n, f| out.push((n.to_owned(), f.to_vec())))?;
        Ok(out)
    }

    #[test]
    fn utf8_and_ascii_torrents_have_one_reading() {
        let files = [FileInfo::new(vec!["第一集.mkv".into()], 1)];
        assert!(!Other::of("第一集", &files, Some(TextEncoding::UTF8)).is_some());
        let files = [FileInfo::new(vec!["a.mkv".into()], 1)];
        assert!(!Other::of("Name", &files, Some(enc("gbk"))).is_some());
        assert!(!Other::of("Name", &files, None).is_some());
        assert_eq!(views(&Other::none()), Ok(vec![]));
    }

    #[test]
    fn a_view_keeps_each_files_size_and_padding() {
        let mut f = FileInfo::new(vec!["第一集.mkv".into()], 7);
        f.padding = true;
        let files = [f];
        let v = views(&Other::of("Name", &files, Some(enc("gbk")))).unwrap();
        assert_eq!(v.len(), 1);
        assert_eq!(v[0].0, "Name");
        let g = &v[0].1[0];
        assert_eq!((g.size, g.padding), (7, true));
        assert!(g.path[0].ends_with(" 第一集.mkv"));
    }

    /// A torrent with no legacy encoding recorded is read in each
    /// candidate encoding, each distinct view once.
    #[test]
    fn no_recorded_encoding_reads_in_each_candidate() {
        let files = [FileInfo::new(vec!["第一集.mkv".into()], 1)];
        let all = views(&Other::of("Name", &files, None)).unwrap();
        assert!(all.len() > 1 && all.len() <= CANDIDATES.len());
        for c in CANDIDATES {
            let one = views(&Other::of("Name", &files, Some(enc(c)))).unwrap();
            if let Some(v) = one.first() {
                assert!(all.contains(v), "{c}");
            }
        }
    }

    /// The least cost the view checks is no more than the filter's own; a
    /// file list past the view's budget or memory is too large, and nothing
    /// is built.
    #[test]
    fn the_least_cost_is_the_filters() {
        for (n, segs) in [(1usize, 1usize), (10, 3), (1000, 8)] {
            let files: Vec<FileInfo> = (0..n)
                .map(|i| FileInfo::new((0..segs).map(|s| format!("s{s}x{i}")).collect(), 1))
                .collect();
            let item = Item {
                hashes: &[],
                name: "n",
                files: &files,
                content_type: ContentType::Other,
            };
            let least = n as u64 * FILE_COST + (n * segs) as u64 * SEGMENT_COST;
            let cost = crate::read_cost(&item).unwrap();
            assert!(least <= cost, "{least} > {cost}");
        }
        let n = (VIEW_BUDGET / FILE_COST) as usize + 1;
        let many = vec![FileInfo::new(vec!["第".into()], 1); n];
        let o = Other::of("n", &many, Some(enc("gbk")));
        assert!(o.is_some());
        assert_eq!(views(&o), Err(ViewTooLarge));
    }

    /// An Always allow that matches the kept name and not a view leaves
    /// the view's verdict to stand; one that matches the torrent's hashes
    /// applies to every view.
    #[test]
    fn an_always_allow_applies_to_each_reading_it_matches() {
        let gbk = enc("gbk");
        let kept = "Caf\u{e9}";
        let word = gbk
            .decode(kept.as_bytes())
            .trim_start_matches("Caf")
            .to_owned();
        let files = [FileInfo::new(vec!["kalo.mkv".into()], 1)];
        let hashes = [[7u8; 20]];
        let item = Item {
            hashes: &hashes,
            name: kept,
            files: &files,
            content_type: ContentType::Other,
        };
        let parse = |q: &str| lodestar_search::parse(q).unwrap();
        let mut e = engine();
        e.rules = crate::RuleList::from(vec![crate::UserRule {
            id: 1,
            query: parse(&word),
            action: Action::Hide,
            enabled: true,
            shadow_until: None,
            unless: None,
        }]);
        let other = Other::of(kept, &files, Some(gbk));
        let judged = |e: &Engine| {
            other.heaviest(e, &item, e.judge(&item, None, 0), |alt| {
                e.judge(alt, None, 0)
            })
        };
        assert_eq!(judged(&e).decision.map(|d| d.action), Some(Action::Hide));
        e.allow = vec![crate::Allow {
            id: 1,
            query: parse(&format!("caf\u{e9} -{word}")),
        }];
        assert_eq!(e.judge(&item, None, 0).decision, None, "allowed as kept");
        assert_eq!(judged(&e).decision.map(|d| d.action), Some(Action::Hide));
        e.allow = vec![crate::Allow {
            id: 1,
            query: parse(&format!("hash:{}", "07".repeat(20))),
        }];
        assert_eq!(judged(&e).decision, None);
    }

    /// A judgment inside `with_budget_scale` reads under the scaled budget:
    /// a torrent past the filter's budget and within the view's is read
    /// whole. The budget goes back to the filter's after, nested, and
    /// after a judgment that unwinds.
    #[test]
    fn the_view_budget_is_scaled_and_restored() {
        let files = vec![FileInfo::new(vec!["a".into()], 1); 160_000];
        let item = Item {
            hashes: &[],
            name: "n",
            files: &files,
            content_type: ContentType::Other,
        };
        assert_eq!(crate::read_cost(&item), None, "past the filter's budget");
        let cost = crate::with_budget_scale(crate::VIEW_BUDGET_SCALE, || crate::read_cost(&item))
            .expect("within the view's budget");
        assert!(cost > crate::BUDGET && cost <= VIEW_BUDGET, "{cost}");
        assert_eq!(crate::read_cost(&item), None, "restored");
        crate::with_budget_scale(2, || {
            crate::with_budget_scale(5, || assert!(crate::read_cost(&item).is_some()));
            assert_eq!(crate::core::budget(), 2 * crate::BUDGET, "nested");
        });
        let unwound = std::panic::catch_unwind(|| {
            crate::with_budget_scale(crate::VIEW_BUDGET_SCALE, || panic!("judging"))
        });
        assert!(unwound.is_err());
        assert_eq!(crate::core::budget(), crate::BUDGET, "after an unwind");
    }

    /// A name held only as bytes is judged as read in each candidate
    /// encoding where it isn't UTF-8, and in each of those names' views;
    /// UTF-8 bytes in plain ASCII are judged once.
    #[test]
    fn a_name_held_as_bytes_is_judged_in_every_reading() {
        let e = engine();
        let gbk = enc("gbk");
        let raw = gbk.encode_exact("第一集").unwrap();
        let kept = String::from_utf8_lossy(&raw).into_owned();
        let mut seen = Vec::new();
        let v = heaviest_of_bytes(&e, &raw, &kept, Verdict::default(), |n| {
            seen.push(n.to_owned());
            Verdict::default()
        });
        assert_eq!(v.decision, None);
        assert!(seen.iter().any(|n| n == "第一集"), "{seen:?}");
        assert!(seen.iter().all(|n| n != &kept));
        // The heaviest stands.
        let held = Verdict {
            decision: Some(e.unjudgeable()),
            shadow: Vec::new(),
        };
        let v = heaviest_of_bytes(&e, &raw, &kept, Verdict::default(), |n| {
            if n == "第一集" {
                held.clone()
            } else {
                Verdict::default()
            }
        });
        assert_eq!(v.decision, held.decision);
        let v = heaviest_of_bytes(
            &e,
            b"plain",
            "plain",
            Verdict::default(),
            |_| unreachable!(),
        );
        assert_eq!(v.decision, None);
    }

    /// The heaviest verdict stands, whichever view gives it; a view too
    /// large to judge is held as too large.
    #[test]
    fn the_heaviest_reading_decides() {
        let e = engine();
        let hashes = [[7u8; 20]];
        let files = [FileInfo::new(vec!["第一集.mkv".into()], 1)];
        let item = Item {
            hashes: &hashes,
            name: "Holiday",
            files: &files,
            content_type: ContentType::Other,
        };
        let clean = e.judge(&item, None, 0);
        assert_eq!(clean.decision, None);
        let held = Verdict {
            decision: Some(e.unjudgeable()),
            shadow: Vec::new(),
        };
        let other = Other::of("Holiday", &files, None);
        let mut seen = 0;
        let v = other.heaviest(&e, &item, clean.clone(), |alt| {
            seen += 1;
            assert_ne!(alt.files[0].path, files[0].path);
            if seen == 2 {
                held.clone()
            } else {
                clean.clone()
            }
        });
        assert!(seen >= 2);
        assert_eq!(v.decision, held.decision);
        let v = other.heaviest(&e, &item, held.clone(), |_| clean.clone());
        assert_eq!(v.decision, held.decision);
        // The locked floor's drop is final: no view is judged.
        let floor = Verdict {
            decision: Some(crate::Decision {
                rule: crate::RuleRef::Core(crate::CoreRule::Cs1a),
                action: Action::Drop,
                evidence: Vec::new(),
            }),
            shadow: Vec::new(),
        };
        let v = other.heaviest(&e, &item, floor.clone(), |_| unreachable!());
        assert_eq!(v.decision, floor.decision);
        let v = heaviest_of_bytes(
            &e,
            b"Caf\xe9",
            "Caf\u{fffd}",
            floor.clone(),
            |_| unreachable!(),
        );
        assert_eq!(v.decision, floor.decision);
        let v = Other::none().heaviest(&e, &item, clean.clone(), |_| unreachable!());
        assert_eq!(v.decision, None);
        let n = (VIEW_BUDGET / FILE_COST) as usize + 1;
        let many = vec![FileInfo::new(vec!["第".into()], 1); n];
        let big = Other::of("n", &many, Some(enc("gbk")));
        let v = big.heaviest(&e, &item, clean, |_| unreachable!());
        assert!(v.decision.is_some_and(|d| d.action >= Action::Quarantine));
    }
}
