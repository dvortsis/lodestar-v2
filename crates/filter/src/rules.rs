//! Your rules and exceptions, and the CSX-5 override list (§20.2, §20.5.5,
//! §20.12). Each stores only what it needs to work: the match, its
//! scope, the rule it applies to and its dates. Never an author, a reason
//! or a history (§20.11).

use lodestar_search::Node;

use crate::core::{Action, Item};
use crate::engine::RuleRef;
use crate::hash::TermSet;
use crate::matcher::{Doc, Reading};
use crate::normalize::{self, Token};
use crate::payload::payload_sig;
use crate::prefilter::RuleList;

/// A classification rule (§20.9): every torrent the query matches is
/// stored as adult (or not), like a per-torrent correction. Filtering
/// judges detection's own classification, so a Not adult rule can't take a
/// torrent out of the Adult-only core checks; an Is adult rule adds them
/// ([`Engine::judge_classified`](crate::Engine::judge_classified)).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ClassRule {
    pub id: u32,
    pub query: Node,
    pub adult: bool,
}

/// Classification rules kept at most (§16): each one is checked against
/// every torrent its narrowing lets through.
pub const MAX_CLASS_RULES: usize = 1_000;

/// The classification rules, oldest first, indexed like your rules so a
/// torrent meets only those that could match it.
#[derive(Debug, Clone, Default)]
pub struct ClassRules {
    list: RuleList,
    adult: Vec<bool>,
}

impl ClassRules {
    pub fn new(rules: Vec<ClassRule>) -> ClassRules {
        let adult = rules.iter().map(|r| r.adult).collect();
        let list = rules
            .into_iter()
            .map(|r| UserRule {
                id: r.id,
                query: r.query,
                action: Action::Flag,
                enabled: true,
                shadow_until: None,
                unless: None,
            })
            .collect();
        ClassRules { list, adult }
    }

    pub fn len(&self) -> usize {
        self.adult.len()
    }

    pub fn is_empty(&self) -> bool {
        self.adult.is_empty()
    }

    /// Whether any rule is Is adult.
    pub(crate) fn any_adult(&self) -> bool {
        self.adult.contains(&true)
    }

    /// The newest matching rule's Is adult (`true`) or Not adult (`false`).
    pub(crate) fn decide(&self, doc: &Doc) -> Option<bool> {
        if self.is_empty() {
            return None;
        }
        doc.candidates(&self.list, &[])
            .into_iter()
            .rev()
            .find(|&i| doc.matches_compiled(self.list.compiled(i).0, &[]))
            .map(|i| self.adult[i as usize])
    }
}

/// A saved query plus an action (layer 3).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserRule {
    pub id: u32,
    pub query: Node,
    pub action: Action,
    pub enabled: bool,
    /// Logs what it would do, changing nothing, until then (§20.3).
    pub shadow_until: Option<i64>,
    /// Context the rule never acts in (§20.4).
    pub unless: Option<Node>,
}

/// What an exception or override entry matches.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Match {
    /// Exact torrents: every hash form. Never their payload signature.
    Hashes(Vec<[u8; 20]>),
    /// Identical payloads (false-positive exceptions only; see
    /// [`exception_matches`]).
    Payload(u64),
    /// A word or phrase, normalized like the core's matching.
    Keyword(String),
    Query(Node),
}

/// A false-positive exception or an `unless` added to one rule (§20.12).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exception {
    pub id: u32,
    pub rule: RuleRef,
    pub what: Match,
}

/// *Always allow*: skips your rules and the packs, never the core.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Allow {
    pub id: u32,
    pub query: Node,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Strength {
    /// Bypasses every non-floor rule.
    Override,
    /// The keyword stops counting as evidence; everything else counts.
    Neutralize,
}

impl Strength {
    pub fn as_str(self) -> &'static str {
        match self {
            Strength::Override => "override",
            Strength::Neutralize => "neutralize",
        }
    }

    pub fn from_name(name: &str) -> Option<Strength> {
        [Strength::Override, Strength::Neutralize]
            .into_iter()
            .find(|s| s.as_str() == name)
    }
}

/// A CSX-5 entry: always allowed, past every filter but the floor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Override {
    pub id: u32,
    pub what: Match,
    pub strength: Strength,
    /// Narrows the entry (`jailbait type:adult`).
    pub scope: Option<Node>,
    pub expires_at: Option<i64>,
    pub shadow_until: Option<i64>,
}

/// Why an entry can't be saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid(pub &'static str);

impl std::fmt::Display for Invalid {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

impl std::error::Error for Invalid {}

impl Override {
    pub fn validate(&self) -> Result<(), Invalid> {
        match (&self.what, self.strength) {
            (Match::Payload(_), _) => Err(Invalid(
                "override entries match exact torrents, keywords or queries, never payloads",
            )),
            (Match::Keyword(k), _) if keyword_tokens(k).is_empty() => {
                Err(Invalid("the keyword is empty"))
            }
            // A character that shows as nothing, or a format mark or line
            // break, inside a word: the keyword reads as one word joined and
            // as two the way torrents were read before, so it would match
            // neither as written.
            (Match::Keyword(k), _) if keyword_tokens(k) != keyword_tokens_split(k) => Err(Invalid(
                "the keyword has an invisible character, format mark or line break inside a word; type it without one",
            )),
            (Match::Keyword(k), Strength::Neutralize) if keyword_tokens(k).len() > 1 => {
                Err(Invalid("Neutralize term takes one word"))
            }
            (Match::Hashes(_) | Match::Query(_), Strength::Neutralize) => {
                Err(Invalid("Neutralize term is for keywords"))
            }
            _ => Ok(()),
        }
    }

    /// What judging needs of the entry that doesn't depend on the
    /// torrent: a keyword's tokens, and the neutralized word, its hash for
    /// the core and its key for queries ([`crate::matcher::neutral_key`]).
    fn prepare(&self) -> Prepared {
        let (keyword, keyword_split) = match &self.what {
            Match::Keyword(k) => {
                let (joined, split) = (keyword_tokens(k), keyword_tokens_split(k));
                let split = (split != joined).then_some(split);
                (joined, split)
            }
            _ => (Vec::new(), None),
        };
        // A Neutralize keyword is one word. One that reads as more in the
        // earlier reading couldn't have been saved then, so it doesn't
        // apply ([`override_matches`]). One that reads as one word there
        // reads as the same word joined (`a_neutral_word_reads_the_same`),
        // so one neutral set serves both readings.
        let never = self.strength == Strength::Neutralize
            && keyword_split.as_ref().is_some_and(|s| s.len() > 1);
        let neutral = match (&self.what, self.strength) {
            (Match::Keyword(k), Strength::Neutralize) => keyword
                .first()
                .map(|t| (t.hash, crate::matcher::neutral_key(k))),
            _ => None,
        };
        Prepared {
            keyword,
            keyword_split,
            never,
            neutral,
        }
    }
}

/// An [`Override`] worked out once per entry list, not per torrent
/// (§20.8).
#[derive(Debug, Clone)]
pub(crate) struct Prepared {
    /// A keyword entry's tokens ([`keyword_tokens`]).
    keyword: Vec<Token>,
    /// Its tokens in the earlier reading ([`keyword_tokens_split`]), if
    /// they differ.
    keyword_split: Option<Vec<Token>>,
    /// A Neutralize entry that is more than one word in the earlier
    /// reading: it never applies.
    never: bool,
    pub(crate) neutral: Option<(u64, String)>,
}

/// Your override and neutralize entries (CSX-5). It reads and changes
/// as a `Vec`; what judging needs of each entry is worked out on the
/// first torrent after a change ([`Override::prepare`]), so a change
/// can't leave it stale.
#[derive(Debug, Clone, Default)]
pub struct OverrideList {
    list: Vec<Override>,
    prepared: std::sync::OnceLock<PreparedList>,
}

/// [`OverrideList`]'s entries worked out, and which are marked
/// ([`OverrideList::marked`]).
#[derive(Debug, Clone)]
struct PreparedList {
    entries: Box<[Prepared]>,
    marked: Box<[usize]>,
}

impl OverrideList {
    /// The entries whose keyword reads differently in the two readings
    /// (`crate::matcher::Reading`): saved before such keywords were
    /// refused, and usually none. Found once per entry list.
    pub(crate) fn marked(&self) -> impl Iterator<Item = (&Override, &Prepared)> {
        let p = self.prepared_list();
        p.marked.iter().map(|&i| (&self.list[i], &p.entries[i]))
    }

    /// Each entry with what judging needs of it.
    pub(crate) fn prepared(&self) -> impl Iterator<Item = (&Override, &Prepared)> {
        self.list.iter().zip(self.prepared_list().entries.iter())
    }

    fn prepared_list(&self) -> &PreparedList {
        self.prepared.get_or_init(|| {
            let entries: Box<[Prepared]> = self.list.iter().map(Override::prepare).collect();
            let marked = (entries.iter().enumerate())
                .filter(|(_, p)| p.keyword_split.is_some())
                .map(|(i, _)| i)
                .collect();
            PreparedList { entries, marked }
        })
    }
}

impl std::ops::Deref for OverrideList {
    type Target = Vec<Override>;
    fn deref(&self) -> &Vec<Override> {
        &self.list
    }
}

impl std::ops::DerefMut for OverrideList {
    /// Any change goes through here, so the prepared entries are dropped.
    fn deref_mut(&mut self) -> &mut Vec<Override> {
        self.prepared = std::sync::OnceLock::new();
        &mut self.list
    }
}

impl From<Vec<Override>> for OverrideList {
    fn from(list: Vec<Override>) -> OverrideList {
        OverrideList {
            list,
            prepared: Default::default(),
        }
    }
}

impl FromIterator<Override> for OverrideList {
    fn from_iter<I: IntoIterator<Item = Override>>(iter: I) -> OverrideList {
        iter.into_iter().collect::<Vec<_>>().into()
    }
}

impl Exception {
    pub fn validate(&self) -> Result<(), Invalid> {
        if let RuleRef::Core(r) = self.rule
            && r.floor()
        {
            return Err(Invalid(
                "the locked floor has no exceptions: remove the CS-1 entry instead",
            ));
        }
        if let RuleRef::Core(r) = self.rule
            && r.locked()
        {
            return Err(Invalid("a locked rule has no exceptions"));
        }
        if matches!(self.what, Match::Keyword(_)) {
            return Err(Invalid("exceptions match torrents, payloads or queries"));
        }
        Ok(())
    }
}

/// A keyword's normalized tokens: the first token at each word position.
pub(crate) fn keyword_tokens(k: &str) -> Vec<Token> {
    let mut all = Vec::new();
    normalize::tokens(k, &mut all);
    let mut out: Vec<Token> = Vec::new();
    for t in all {
        if out.iter().all(|o| o.pos != t.pos) {
            out.push(t);
        }
    }
    out
}

/// [`keyword_tokens`] in the earlier reading, with the characters
/// [`normalize::Tokenizer::splitting`] names as word breaks.
fn keyword_tokens_split(k: &str) -> Vec<Token> {
    let mut all = Vec::new();
    normalize::Tokenizer::splitting().text(k, &mut all);
    let mut out: Vec<Token> = Vec::new();
    for t in all {
        if out.iter().all(|o| o.pos != t.pos) {
            out.push(t);
        }
    }
    out
}

/// Whether the keyword's words appear in a row in the text.
#[cfg(test)]
fn has_keyword(words: &[Token], text: &str) -> bool {
    let mut tokens = Vec::new();
    normalize::tokens(text, &mut tokens);
    in_a_row(words, &tokens)
}

/// Whether the keyword's words appear in a row in these tokens.
pub(crate) fn in_a_row(words: &[Token], tokens: &[Token]) -> bool {
    let Some(first) = words.first() else {
        return false;
    };
    tokens.iter().filter(|t| t.hash == first.hash).any(|start| {
        words.iter().enumerate().skip(1).all(|(i, w)| {
            tokens
                .iter()
                .any(|t| t.pos == start.pos + i as u32 && t.hash == w.hash)
        })
    })
}

/// Whether a [`Match`] covers the torrent in one [`Reading`].
pub(crate) fn matches(what: &Match, item: &Item, doc: &Doc, reading: Reading) -> bool {
    match what {
        Match::Keyword(k) => {
            let split = (reading == Reading::Before).then(|| keyword_tokens_split(k));
            keyword_in(&keyword_tokens(k), split.as_deref(), doc, reading)
        }
        _ => matches_prepared(what, &[], None, item, doc, reading),
    }
}

/// Whether exception `e` covers the torrent in one [`Reading`]. Payload
/// exceptions follow CS-8a's payload rules, and apply only to a complete
/// file list.
pub(crate) fn exception_matches(e: &Exception, item: &Item, doc: &Doc, reading: Reading) -> bool {
    match &e.what {
        Match::Payload(sig) => {
            complete_list(doc)
                && payload_sig(item.files).is_some_and(|p| p.specific && p.sig == *sig)
        }
        what => matches(what, item, doc, reading),
    }
}

/// Whether the torrent's file list is complete: not a partial import
/// ([`lodestar_store::flags::FILES_PARTIAL`]). One judged without facts
/// is a fetched info dict, whose list is always whole.
fn complete_list(doc: &Doc) -> bool {
    doc.facts
        .is_none_or(|f| f.flags & lodestar_store::flags::FILES_PARTIAL == 0)
}

/// [`matches`] for an entry whose keyword tokens are worked out.
pub(crate) fn override_matches(
    o: &Override,
    p: &Prepared,
    item: &Item,
    doc: &Doc,
    reading: Reading,
) -> bool {
    if reading == Reading::Before && p.never {
        return false;
    }
    let split = p.keyword_split.as_deref();
    matches_prepared(&o.what, &p.keyword, split, item, doc, reading)
}

fn matches_prepared(
    what: &Match,
    keyword: &[Token],
    keyword_split: Option<&[Token]>,
    item: &Item,
    doc: &Doc,
    reading: Reading,
) -> bool {
    match what {
        Match::Hashes(hs) => item.hashes.iter().any(|h| hs.contains(h)),
        Match::Payload(sig) => payload_sig(item.files).is_some_and(|p| p.sig == *sig),
        Match::Keyword(_) => keyword_in(keyword, keyword_split, doc, reading),
        Match::Query(q) => doc.matches_within(q, &[]),
    }
}

/// Whether a keyword's words are in a row in the name or a path, in one
/// [`Reading`]: the keyword and the text read the same way. `split` is the
/// keyword in the earlier reading, if it differs.
fn keyword_in(words: &[Token], split: Option<&[Token]>, doc: &Doc, reading: Reading) -> bool {
    match (reading, doc.normalized_split()) {
        (Reading::Before, Some(mut texts)) => {
            let words = split.unwrap_or(words);
            texts.any(|t| in_a_row(words, t))
        }
        (Reading::Before, None) => {
            let words = split.unwrap_or(words);
            doc.normalized().any(|t| in_a_row(words, t))
        }
        (Reading::Joined, _) => doc.normalized().any(|t| in_a_row(words, t)),
    }
}

/// The neutral sets of the active Neutralize entries.
pub(crate) fn neutral_sets(entries: &[&Prepared]) -> (TermSet, Vec<String>) {
    let mut set = TermSet::default();
    let mut words = Vec::new();
    for e in entries {
        if let Some((h, w)) = &e.neutral {
            set.insert(*h);
            // A word of no letters or digits has no key to compare.
            if !w.is_empty() {
                words.push(w.clone());
            }
        }
    }
    (set, words)
}

#[cfg(test)]
mod tests {
    use super::*;
    use lodestar_search::parse;

    fn entry(what: Match, strength: Strength) -> Override {
        Override {
            id: 1,
            what,
            strength,
            scope: None,
            expires_at: None,
            shadow_until: None,
        }
    }

    #[test]
    fn validation() {
        let kw = |k: &str| Match::Keyword(k.into());
        assert!(entry(kw("alpha"), Strength::Neutralize).validate().is_ok());
        assert!(
            entry(kw("alpha beta"), Strength::Neutralize)
                .validate()
                .is_err()
        );
        assert!(
            entry(kw("alpha beta"), Strength::Override)
                .validate()
                .is_ok()
        );
        assert!(entry(kw(" "), Strength::Override).validate().is_err());
        assert!(
            entry(Match::Payload(1), Strength::Override)
                .validate()
                .is_err()
        );
        let q = Match::Query(parse("alpha").unwrap());
        assert!(entry(q, Strength::Neutralize).validate().is_err());
        let floor = Exception {
            id: 1,
            rule: RuleRef::Core(crate::CoreRule::Cs1a),
            what: Match::Hashes(vec![[0; 20]]),
        };
        assert!(floor.validate().is_err());
    }

    #[test]
    fn keywords_resist_evasion() {
        let w = keyword_tokens("alpha beta");
        assert_eq!(w.len(), 2);
        assert!(has_keyword(&w, "The.Alpha.Beta.2019"));
        assert!(has_keyword(&w, "the al\u{200B}pha b3ta"));
        assert!(!has_keyword(&w, "beta alpha"));
        assert!(!has_keyword(&w, "alphabet"));
    }

    proptest::proptest! {
        /// A keyword of one word in the earlier reading has the same first
        /// word joined, so a Neutralize entry neutralizes the same word in
        /// both readings.
        #[test]
        fn a_neutral_word_reads_the_same(
            k in "([a-c]{1,3}|[0-9]{1,2}|[@$]|é|\u{200B}|\u{2065}|\u{E0001}|\u{1D173}|\u{0605}|\u{08E2}|\u{FFF9}|\u{13430}|\u{2028}| ){1,6}",
        ) {
            let split = keyword_tokens_split(&k);
            if split.len() == 1 {
                let joined = keyword_tokens(&k);
                proptest::prop_assert_eq!(joined.first().map(|t| t.hash), Some(split[0].hash), "{:?}", k);
            }
        }
    }
}
