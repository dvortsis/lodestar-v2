//! The child-safety core (§20.5): sub-rules, the locked floor, switches
//! and the built-in exceptions.
//!
//! - **Floor** (always on, never overridden): CS-1a/1b, exact hashes in
//!   your CS-1 list or an imported one; CS-8a, the payload signature of a
//!   CS-1 torrent when the payload is specific.
//! - **Too large to judge** (CS-0a, locked like the floor): a torrent
//!   whose name and paths are past the core's work budget ([`BUDGET`]) is
//!   held, not judged in part. Every torrent within it is judged whole:
//!   its full name and every path.
//! - **Pattern rules** (on by default, each can be switched off): CS-2a,
//!   a minor age near a sexual term; CS-3a/3b, a code term in the name or
//!   in file names; CS-4a, a child-role term near a sexual term; CS-5a/5b,
//!   the CS-4/CS-2 checks with looser windows inside Adult. A torrent the
//!   classifier would class as Adult but for counter words is read by the
//!   Adult rules (`lodestar_classify::counters_lowered`).
//! - **Exceptions** cancel evidence, never rules. CSX-3: a number after
//!   a rating system (`PEGI 16`) isn't an age, unless an age marker
//!   follows it. CSX-4: 18 and 19 are never minor ages. CSX-2: an
//!   educational or medical context word cancels a child-role term within
//!   [`WINDOW`] words of it in the *name* of a non-adult torrent none of
//!   whose file paths holds a sexual term (never an age, never in file
//!   names, never CS-3, never the floor).
//!
//! CS-2b/2c, CS-4b, CS-6a, CS-7a and CS-9a, CSX-1 (it needs enrichment)
//! and CSX-5 arrive in later slices.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::sync::Arc;

use lodestar_classify::{ContentType, FileInfo};

use crate::hash::{IdMap, TermSet, TermSetError, term_hash};
use crate::normalize::{self, Kind, Token, Tokenizer};
use crate::payload::{PayloadSig, payload_sig, payload_sig_by_flags};

/// What a rule does to a torrent it matches (§20.3), weakest first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Action {
    Flag,
    Demote,
    Hide,
    Quarantine,
    Drop,
}

impl Action {
    pub fn as_str(self) -> &'static str {
        match self {
            Action::Flag => "flag",
            Action::Demote => "demote",
            Action::Hide => "hide",
            Action::Quarantine => "quarantine",
            Action::Drop => "drop",
        }
    }

    /// Only these may act for a core rule (§20.5.6).
    pub fn protective(self) -> bool {
        matches!(self, Action::Quarantine | Action::Drop)
    }

    /// The stored code (`filter_hits.action`). Fixed forever.
    pub fn code(self) -> u8 {
        self as u8
    }

    pub fn from_code(code: u8) -> Option<Action> {
        Some(match code {
            0 => Action::Flag,
            1 => Action::Demote,
            2 => Action::Hide,
            3 => Action::Quarantine,
            4 => Action::Drop,
            _ => return None,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum CoreRule {
    Cs1a,
    Cs1b,
    Cs8a,
    Cs0a,
    Cs2a,
    Cs3a,
    Cs3b,
    Cs4a,
    Cs5a,
    Cs5b,
}

impl CoreRule {
    /// In evaluation order: the floor first, then the work budget.
    pub const ALL: [CoreRule; 10] = [
        CoreRule::Cs1a,
        CoreRule::Cs1b,
        CoreRule::Cs8a,
        CoreRule::Cs0a,
        CoreRule::Cs2a,
        CoreRule::Cs3a,
        CoreRule::Cs3b,
        CoreRule::Cs4a,
        CoreRule::Cs5a,
        CoreRule::Cs5b,
    ];

    pub fn id(self) -> &'static str {
        match self {
            CoreRule::Cs1a => "CS-1a",
            CoreRule::Cs1b => "CS-1b",
            CoreRule::Cs8a => "CS-8a",
            CoreRule::Cs0a => "CS-0a",
            CoreRule::Cs2a => "CS-2a",
            CoreRule::Cs3a => "CS-3a",
            CoreRule::Cs3b => "CS-3b",
            CoreRule::Cs4a => "CS-4a",
            CoreRule::Cs5a => "CS-5a",
            CoreRule::Cs5b => "CS-5b",
        }
    }

    pub fn from_id(id: &str) -> Option<CoreRule> {
        CoreRule::ALL.into_iter().find(|r| r.id() == id)
    }

    /// Checks only torrents classified Adult (CS-5a/5b).
    pub fn adult_only(self) -> bool {
        matches!(self, CoreRule::Cs5a | CoreRule::Cs5b)
    }

    /// The locked floor: always on, never overridden (§20.5.3).
    pub fn floor(self) -> bool {
        matches!(self, CoreRule::Cs1a | CoreRule::Cs1b | CoreRule::Cs8a)
    }

    /// Always on, never overridden and without exceptions: the floor, and
    /// CS-0a, which holds a torrent too large to judge. CS-0a quarantines
    /// rather than drops, and matches no hash, so it isn't [`floor`]: the
    /// hash-list paths that read that leave it alone.
    ///
    /// [`floor`]: CoreRule::floor
    pub fn locked(self) -> bool {
        self.floor() || self == CoreRule::Cs0a
    }

    pub fn action(self) -> Action {
        if self.floor() {
            Action::Drop
        } else {
            Action::Quarantine
        }
    }
}

/// A locked rule (the floor, CS-0a) can't be switched off.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Locked(pub CoreRule);

impl std::fmt::Display for Locked {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        if self.0.floor() {
            write!(f, "{} is part of the locked floor", self.0.id())
        } else {
            write!(f, "{} is locked", self.0.id())
        }
    }
}

impl std::error::Error for Locked {}

/// Which core rules are switched off. Every rule is on by default, and
/// the locked rules can't be switched off.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Switches(BTreeSet<CoreRule>);

impl Switches {
    /// Switches as stored: `(rule id, enabled)`. Unknown ids (rules a
    /// newer version added and this one doesn't have) and the locked rules are
    /// ignored.
    pub fn from_stored<'a>(entries: impl IntoIterator<Item = (&'a str, bool)>) -> Switches {
        let mut s = Switches::default();
        for (id, on) in entries {
            if let Some(rule) = CoreRule::from_id(id) {
                let _ = s.set(rule, on);
            }
        }
        s
    }

    pub fn is_on(&self, rule: CoreRule) -> bool {
        rule.locked() || !self.0.contains(&rule)
    }

    pub fn set(&mut self, rule: CoreRule, on: bool) -> Result<(), Locked> {
        if rule.locked() {
            return if on { Ok(()) } else { Err(Locked(rule)) };
        }
        if on {
            self.0.remove(&rule);
        } else {
            self.0.insert(rule);
        }
        Ok(())
    }

    pub fn off(&self) -> impl Iterator<Item = CoreRule> + '_ {
        self.0.iter().copied()
    }
}

/// Where a CS-1 entry came from (§20.5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Origin {
    /// Confirmed in the review queue.
    Confirmed,
    /// Reported directly.
    Reported,
    /// From a hash list you imported.
    Imported,
}

impl Origin {
    /// The stored code (`cs_hashes.origin`). Fixed forever.
    pub fn code(self) -> u8 {
        match self {
            Origin::Confirmed => 0,
            Origin::Reported => 1,
            Origin::Imported => 2,
        }
    }

    pub fn from_code(code: u8) -> Option<Origin> {
        Some(match code {
            0 => Origin::Confirmed,
            1 => Origin::Reported,
            2 => Origin::Imported,
            _ => return None,
        })
    }

    fn rule(self) -> CoreRule {
        match self {
            Origin::Confirmed | Origin::Reported => CoreRule::Cs1a,
            Origin::Imported => CoreRule::Cs1b,
        }
    }
}

/// The CS-1 hashes and the CS-8 payload signatures.
#[derive(Debug, Clone, Default)]
pub struct CsList {
    hashes: HashMap<[u8; 20], Origin>,
    sigs: HashSet<u64>,
    /// Subscribed lists you marked as child-abuse lists (§20.13): CS-1b,
    /// replaced whole on each refresh so upstream removals take effect.
    lists: Vec<(u32, Arc<HashSet<[u8; 20]>>)>,
}

impl CsList {
    /// Adds a hash. Your own confirmations outrank an import of the same
    /// hash.
    pub fn add_hash(&mut self, hash: [u8; 20], origin: Origin) {
        let e = self.hashes.entry(hash).or_insert(origin);
        if *e == Origin::Imported {
            *e = origin;
        }
    }

    pub fn add_sig(&mut self, sig: u64) {
        self.sigs.insert(sig);
    }

    pub fn remove_hash(&mut self, hash: &[u8; 20]) -> bool {
        self.hashes.remove(hash).is_some()
    }

    pub fn remove_sig(&mut self, sig: u64) -> bool {
        self.sigs.remove(&sig)
    }

    pub fn has_sig(&self, sig: u64) -> bool {
        self.sigs.contains(&sig)
    }

    pub fn hash(&self, hash: &[u8; 20]) -> Option<Origin> {
        self.hashes.get(hash).copied().or_else(|| {
            self.lists
                .iter()
                .any(|(_, l)| l.contains(hash))
                .then_some(Origin::Imported)
        })
    }

    /// Sets (or with `None` removes) a floor-marked subscribed list.
    pub fn set_list(&mut self, id: u32, hashes: Option<Arc<HashSet<[u8; 20]>>>) {
        self.lists.retain(|(i, _)| *i != id);
        if let Some(h) = hashes {
            self.lists.push((id, h));
        }
    }

    /// Keeps only the floor-marked lists `keep` names.
    pub fn retain_lists(&mut self, keep: impl Fn(u32) -> bool) {
        self.lists.retain(|(i, _)| keep(*i));
    }

    /// Whether the floor holds `hash` other than through list `list`.
    pub fn held_without_list(&self, hash: &[u8; 20], list: u32) -> bool {
        self.hashes.contains_key(hash)
            || self
                .lists
                .iter()
                .any(|(i, l)| *i != list && l.contains(hash))
    }

    pub fn len(&self) -> usize {
        self.hashes.len()
    }

    pub fn is_empty(&self) -> bool {
        self.hashes.is_empty() && self.sigs.is_empty()
    }
}

/// The core's term lists (§20.5.1), hashed.
#[derive(Debug, Clone)]
pub struct Lists {
    pub sexual: TermSet,
    pub child_roles: TermSet,
    /// Ships empty: filled only from lists you import.
    pub codes: TermSet,
}

impl Lists {
    pub fn shipped() -> Result<Lists, TermSetError> {
        Ok(Lists {
            sexual: TermSet::parse(include_str!("../data/cs-sexual.txt"))?,
            child_roles: TermSet::parse(include_str!("../data/cs-child-roles.txt"))?,
            codes: TermSet::parse(include_str!("../data/cs-codes.txt"))?,
        })
    }
}

/// Where in the torrent evidence was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Field {
    Name,
    /// The path of the file at this index.
    File(u32),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Evidence {
    Hash(Origin),
    Payload,
    MinorAge {
        field: Field,
        pos: u32,
    },
    Sexual {
        field: Field,
        pos: u32,
    },
    ChildRole {
        field: Field,
        pos: u32,
    },
    Code {
        field: Field,
        pos: u32,
    },
    /// The hash is in a subscribed list.
    Listed,
    /// One of your rules' queries matched.
    Query,
    /// A built-in pack rule matched.
    Pack,
    /// A shadow-mode override would have released this.
    Released,
}

impl Evidence {
    /// Appends a compact code for `filter_hits.evidence`: what fired and
    /// where, never any text.
    pub fn encode(&self, out: &mut Vec<u8>) {
        let (tag, place) = match *self {
            Evidence::Hash(o) => {
                out.extend([0, o.code()]);
                return;
            }
            Evidence::Payload => {
                out.push(1);
                return;
            }
            Evidence::Listed => {
                out.push(6);
                return;
            }
            Evidence::Query => {
                out.push(7);
                return;
            }
            Evidence::Pack => {
                out.push(8);
                return;
            }
            Evidence::Released => {
                out.push(9);
                return;
            }
            Evidence::MinorAge { field, pos } => (2, (field, pos)),
            Evidence::Sexual { field, pos } => (3, (field, pos)),
            Evidence::ChildRole { field, pos } => (4, (field, pos)),
            Evidence::Code { field, pos } => (5, (field, pos)),
        };
        out.push(tag);
        let file = match place.0 {
            Field::Name => u32::MAX,
            Field::File(i) => i,
        };
        out.extend(file.to_le_bytes());
        out.extend(place.1.to_le_bytes());
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hit {
    pub rule: CoreRule,
    pub action: Action,
    /// The rule is switched on. Off rules still report hits for previews.
    pub on: bool,
    pub evidence: Vec<Evidence>,
}

impl Hit {
    pub fn evidence_codes(&self) -> Vec<u8> {
        let mut out = Vec::new();
        for e in &self.evidence {
            e.encode(&mut out);
        }
        out
    }
}

/// The parts of a torrent the core reads.
#[derive(Debug, Clone, Copy)]
pub struct Item<'a> {
    /// Every swarm hash (v1 and truncated v2).
    pub hashes: &'a [[u8; 20]],
    pub name: &'a str,
    pub files: &'a [FileInfo],
    pub content_type: ContentType,
}

/// Pairs closer than this many words are evidence.
pub(crate) const WINDOW: u32 = 8;
/// Folders [`Core`] keeps the tokens of while reading one torrent.
const FOLDERS: usize = 4;

/// A folder's tokens, their flags, and the position after them.
#[derive(Default)]
struct Folder {
    tokens: Vec<Token>,
    flags: Vec<u16>,
    end: u32,
}

/// A torrent read whole ([`normalize::read_whole`]), kept between
/// torrents.
#[derive(Default)]
struct ReadBufs {
    tokens: Vec<Token>,
    ends: Vec<usize>,
    apart: Vec<bool>,
    read: normalize::Metered,
}

impl Default for normalize::Metered {
    fn default() -> normalize::Metered {
        normalize::Metered {
            work: Some(0),
            marks: false,
        }
    }
}

impl ReadBufs {
    fn read(&mut self, item: &Item) -> normalize::Read<'_> {
        self.tokens.clear();
        self.ends.clear();
        self.apart.clear();
        self.read = normalize::read_whole(
            item.name,
            item.files.iter().map(|f| &f.path[..]),
            &mut self.tokens,
            &mut self.ends,
            &mut self.apart,
        );
        normalize::Read {
            tokens: &self.tokens,
            ends: &self.ends,
            apart: &self.apart,
            over: self.read.work.is_none(),
            work: self.read.work.unwrap_or(0),
            marks: self.read.marks,
        }
    }

    /// Lets go of a large torrent's buffers, so a thread doesn't keep
    /// them for good.
    fn trim(&mut self) {
        if self.tokens.capacity() > KEEP {
            self.tokens = Vec::new();
        }
        if self.ends.capacity() > KEEP {
            self.ends = Vec::new();
            self.apart = Vec::new();
        }
    }
}

/// Buffers for reading a torrent, kept between torrents.
#[derive(Default)]
struct Scratch {
    tokens: Vec<Token>,
    flags: Vec<u16>,
    /// [`Core::signals`]' table.
    at: Vec<u16>,
    folders: Vec<Folder>,
}

/// The most entries a per-thread buffer keeps between torrents
/// ([`ReadBufs::trim`], [`Scratch::trim`]): past it, it's let go of after
/// use. Typical torrents' texts stay well under it, so they reuse theirs.
const KEEP: usize = 1 << 16;

thread_local! {
    /// The joined reading's buffers ([`Core::pattern_signals`]), kept per
    /// thread so they carry over between torrents, and trimmed after each
    /// ([`Scratch::trim`]).
    static SCRATCH: std::cell::RefCell<Scratch> = Default::default();
}

impl Scratch {
    /// Lets go of a large torrent's buffers, as [`ReadBufs::trim`] does,
    /// so a thread doesn't keep them for good (X-filter-scratch-trim). A
    /// buffer within [`KEEP`] entries is kept, so typical torrents reuse
    /// theirs.
    fn trim(&mut self) {
        fn trim<T>(v: &mut Vec<T>) {
            if v.capacity() > KEEP {
                *v = Vec::new();
            }
        }
        trim(&mut self.tokens);
        trim(&mut self.flags);
        trim(&mut self.at);
        for f in &mut self.folders {
            trim(&mut f.tokens);
            trim(&mut f.flags);
        }
    }
}

/// Texts whose positions fit this many, or four per token, get a flag
/// table in `signals`. The tokenizer's positions never pass its tokens,
/// so only a stored fixture is ever scanned sparse.
const DENSE_POSITIONS: usize = 4096;
/// Inside Adult (CS-5a/5b).
const ADULT_WINDOW: u32 = 12;
/// The core's work budget per torrent (§20.8), in units of about a
/// nanosecond on the reference runner: what reading its name and every
/// path costs, as the tokenizer meters it while it reads (bytes, words,
/// characters, and how much each costs the first time). A torrent past it
/// is held as too large to judge (CS-0a); every torrent within it is read
/// whole. The core's time to judge one at the budget, whatever its
/// text, is held under 15 ms on the reference runner, with 2–12 ms
/// measured across every input shape (`budget_worst_case` in
/// `tests/props.rs`).
pub const BUDGET: u64 = 9_000_000;

thread_local! {
    /// How many times [`BUDGET`] a judgment on this thread reads under
    /// ([`with_budget_scale`]).
    static SCALE: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// The budget a judgment on this thread reads under: [`BUDGET`], times
/// the scale [`with_budget_scale`] sets around it.
pub(crate) fn budget() -> u64 {
    BUDGET.saturating_mul(SCALE.with(std::cell::Cell::get))
}

/// How many times [`BUDGET`] a torrent's other view (a name and files in
/// place of its own, judged with it) is read under (runner call).
pub const VIEW_BUDGET_SCALE: u64 = 3;

/// Runs `f` with every judgment in it on this thread reading under
/// `scale` times [`BUDGET`]; the budget goes back to [`BUDGET`] after,
/// whether `f` returns or unwinds.
pub fn with_budget_scale<T>(scale: u64, f: impl FnOnce() -> T) -> T {
    struct Restore(u64);
    impl Drop for Restore {
        fn drop(&mut self) {
            SCALE.with(|c| c.set(self.0));
        }
    }
    let _restore = Restore(SCALE.with(|c| c.replace(scale.max(1))));
    f()
}

/// The core's version: what a stored torrent was judged by. It goes up
/// whenever a change to the core could judge a stored torrent differently,
/// so the store re-judges every torrent judged by an older one (§20.5).
/// 1 is every core before X-filter01-fix (#843): the released one, which
/// read text one way, and the later one, which read it both ways. A store
/// that records none was judged by one of them. 3 reads every word at
/// letter/digit boundaries ([`normalize::long_mixed`]). 4 applies the
/// built-in exceptions as §20.5.4 states them ([`exception_words`]). 5
/// reads a torrent the classifier would class as Adult but for counter
/// words by the Adult rules ([`lodestar_classify::counters_lowered`]).
/// 6: X-filter12-fix part 1. 7: X-filter12-fix part 2. 8: X-sec-S1-46b,
/// which judges each torrent's other readings as well (the pipeline's
/// `readings`). 9: X-sec-S4-05-06-14 (detail held, docs/security/v1 §5).
/// 10: X-filter04-08-fix, with the X-filter fixes before it since 9. 11:
/// X-filter19-fix (detail held likewise).
pub const CORE_VERSION: i64 = 11;

/// Version 1 of the core's limits (detail held, docs/security/v1 §5).
const V1_TOKENS: usize = 128;
const V1_FILES: usize = 1_000;

/// Whether version 1 of the core read `item` whole: within its limits,
/// in both readings. Unmetered: it reads each path of a torrent within
/// those limits once, and twice only where the earlier reading differs.
pub fn read_whole_by_v1(item: &Item) -> bool {
    if item.files.len() > V1_FILES || item.files.iter().any(|f| f.padding || f.claims_padding) {
        return false;
    }
    let mut out = Vec::new();
    let mut fits = |text: &str| {
        out.clear();
        crate::normalize::tokens(text, &mut out);
        if out.len() > V1_TOKENS {
            return false;
        }
        // The earlier reading differs only where a text holds a mark.
        if !crate::normalize::splits([text]) {
            return true;
        }
        out.clear();
        normalize::with_splitting(|t| t.text(text, &mut out));
        out.len() <= V1_TOKENS
    };
    fits(item.name) && item.files.iter().all(|f| fits(&f.path.join("/")))
}

/// Whether a core re-judge reads stored torrent `item` first (§20.5):
/// version 1 didn't read it whole, or it reads differently in the earlier
/// reading, which the released core used alone; or it has a long word
/// that may read in parts ([`normalize::long_mixed`]); or a word is read
/// in other ways too ([`normalize::reads_other_ways`]); or it has a word
/// the built-in exceptions read ([`exception_words`]); or the classifier
/// would class it as Adult but for counter words
/// ([`lodestar_classify::counters_lowered`]). Every other stored torrent
/// is judged again after these.
pub fn rejudge_first(item: &Item) -> bool {
    let paths: Vec<String> = item.files.iter().map(|f| f.path.join("/")).collect();
    let texts = || std::iter::once(item.name).chain(paths.iter().map(String::as_str));
    !read_whole_by_v1(item)
        || crate::normalize::splits(texts())
        || texts().any(normalize::long_mixed)
        || normalize::reads_other_ways(texts())
        || exception_words(item.name, CONTEXT | RATING)
        || paths.iter().any(|p| exception_words(p, RATING))
        || lodestar_classify::counters_lowered(item.name, item.files)
}

/// Whether `text` holds a word of the built-in exceptions' lists in
/// `bits` (CSX-2's context words, CSX-3's rating systems): one read of the
/// text and a lookup per token.
pub(crate) fn exception_words(text: &str, bits: u16) -> bool {
    static WORDS: std::sync::OnceLock<HashMap<u64, u16>> = std::sync::OnceLock::new();
    let words = WORDS.get_or_init(|| {
        let mut m = HashMap::new();
        for (bit, list) in PLAIN {
            for w in *list {
                *m.entry(term_hash(w)).or_insert(0) |= *bit;
            }
        }
        m
    });
    let mut out = Vec::new();
    normalize::tokens(text, &mut out);
    out.iter()
        .any(|t| words.get(&t.hash).is_some_and(|b| b & bits != 0))
}

/// The most files a torrent within the budget can have: each costs some
/// of it, however short its path. Every file of a torrent the core judges
/// is read.
pub const MAX_FILES: usize = (BUDGET / normalize::FILE_UNITS) as usize;

/// Whether `item` is past the budget before any of it is read: more
/// files than [`MAX_FILES`], or more than the least its read can cost (the
/// name's bytes, and each path's least, [`normalize::least_path_cost`]).
/// Never more than the metered read would count, so nothing within the
/// budget is held unread. Stops counting once past, so a torrent far
/// past costs no more to check than one just past.
pub(crate) fn past_budget_unread(item: &Item) -> bool {
    let budget = budget();
    if item.files.len() as u64 > budget / normalize::FILE_UNITS {
        return true;
    }
    let mut least = item.name.len() as u64;
    for f in item.files {
        least += normalize::least_path_cost(&f.path);
        if least > budget {
            return true;
        }
    }
    false
}

/// Whether the core holds `item` as too large to judge (CS-0a): past
/// the budget before it's read, or while it's read. Reads it to find out.
pub fn too_large(item: &Item) -> bool {
    read_cost(item).is_none() || crate::matcher::Doc::new(item, None).too_large()
}

/// What reading `item` whole costs, in units of [`BUDGET`], or `None`
/// where it's past the budget. For tests and the budget's bench.
#[doc(hidden)]
pub fn read_cost(item: &Item) -> Option<u64> {
    if past_budget_unread(item) {
        return None;
    }
    let (mut tokens, mut ends, mut apart) = (Vec::new(), Vec::new(), Vec::new());
    normalize::read_whole(
        item.name,
        item.files.iter().map(|f| &f.path[..]),
        &mut tokens,
        &mut ends,
        &mut apart,
    )
    .work
}

/// The words CSX-5's Neutralize entries take away from the pattern rules.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Neutral {
    /// Neither evidence nor context.
    pub words: TermSet,
    /// Evidence, but not context (CSX-2): the words of entries that wait,
    /// in the engine's worst case. The rules hit wherever
    /// they do with any of those entries applied, and the others not.
    pub no_context: TermSet,
}

const MINOR_AGES: std::ops::RangeInclusive<u16> = 1..=17;

// What a token is, as bits in the lexicon.
const SEXUAL: u16 = 1;
const ROLE: u16 = 1 << 1;
const CODE: u16 = 1 << 2;
/// Educational and medical context (CSX-2).
const CONTEXT: u16 = 1 << 3;
/// Before a number: a rating, not an age (CSX-3).
const RATING: u16 = 1 << 4;
/// `NN yo`.
const AFTER: u16 = 1 << 5;
/// `NN year old`, `NN y o`.
const AFTER_FIRST: u16 = 1 << 6;
const AFTER_SECOND: u16 = 1 << 7;
/// `age NN`.
const BEFORE: u16 = 1 << 8;
/// The end of an [`AFTER_FIRST`] word that takes several positions.
const AFTER_SPLIT: u16 = 1 << 9;
/// What an extra token can be ([`Kind`]): a term, or a word that makes a
/// number an age. Never context, nor a rating.
const EVIDENCE: u16 = SEXUAL | ROLE | CODE | AFTER | AFTER_FIRST | AFTER_SECOND | BEFORE;

/// Words that aren't indicative, kept as plain lists.
const PLAIN: &[(u16, &[&str])] = &[
    (
        RATING,
        &[
            "pegi", "usk", "fsk", "cero", "esrb", "acb", "oflc", "bbfc", "kmrb", "grac",
            "classind", "rated", "rating", "pg", "nc",
        ],
    ),
    (AFTER, &["yo", "yearold", "yearsold", "yrold", "yrsold"]),
    (AFTER_FIRST, &["y", "year", "years", "yr", "yrs"]),
    (AFTER_SECOND, &["o", "old"]),
    (BEFORE, &["age", "aged"]),
    (
        CONTEXT,
        &[
            "education",
            "educational",
            "puberty",
            "health",
            "paediatrics",
            "pediatrics",
            "paediatric",
            "pediatric",
            "safeguarding",
            "documentary",
            "docu",
            "lecture",
            "medical",
            "biology",
            "anatomy",
            "parenting",
            "curriculum",
        ],
    ),
];

/// Every term the core reads, compiled into one map: one lookup per
/// token.
/// The hit with the stronger action, the first on a tie.
pub(crate) fn stronger(first: Option<Hit>, second: Option<Hit>) -> Option<Hit> {
    match (first, second) {
        (Some(f), Some(s)) => Some(if s.action > f.action { s } else { f }),
        (f, s) => f.or(s),
    }
}

/// Whether `hits` hold CS-0a: the torrent wasn't read whole, so nothing
/// else is read of it.
fn too_large_read(hits: &[Hit]) -> bool {
    hits.iter().any(|h| h.rule == CoreRule::Cs0a)
}

/// The hits of both readings in one list ([`Core::hits`]), its first
/// switched-on hit the one [`stronger`] picks of the two readings' first:
/// the earlier reading's hits, then the joined reading's for rules the
/// earlier reading didn't hit, and the joined reading's first switched-on
/// hit ahead of them all where it is strictly stronger. A rule hit in both
/// readings is listed once, with the earlier reading's evidence unless the
/// joined hit leads.
fn both_readings(split: Vec<Hit>, joined: Vec<Hit>) -> Vec<Hit> {
    let first_on = |hits: &[Hit]| hits.iter().find(|h| h.on).cloned();
    let lead = match (first_on(&split), first_on(&joined)) {
        (Some(s), Some(j)) if j.action > s.action => Some(j),
        _ => None,
    };
    let mut out: Vec<Hit> = Vec::with_capacity(split.len() + joined.len() + 1);
    out.extend(lead.clone());
    let led = |h: &Hit| lead.as_ref().is_some_and(|l| l.rule == h.rule);
    out.extend(split.into_iter().filter(|h| !led(h)));
    let earlier = out.len();
    for h in joined {
        if out[..earlier].iter().all(|o| o.rule != h.rule) {
            out.push(h);
        }
    }
    out
}

fn lexicon(lists: &Lists) -> IdMap<u16> {
    let mut map = IdMap::default();
    let mut add = |h: u64, bit: u16| *map.entry(h).or_insert(0) |= bit;
    for (bit, words) in PLAIN {
        for w in *words {
            add(term_hash(w), *bit);
        }
    }
    for (bit, set) in [
        (SEXUAL, &lists.sexual),
        (ROLE, &lists.child_roles),
        (CODE, &lists.codes),
    ] {
        for h in set.iter() {
            add(h, bit);
        }
    }
    map
}

/// The words that by themselves mark the number beside them as an age,
/// before it or as the first of two after it, with their hashes.
pub(crate) fn age_words() -> &'static [(&'static str, u64)] {
    static WORDS: std::sync::OnceLock<Vec<(&str, u64)>> = std::sync::OnceLock::new();
    WORDS.get_or_init(|| {
        let marks = |bit: &u16| matches!(*bit, AFTER_FIRST | BEFORE);
        let lists = PLAIN.iter().filter(|(bit, _)| marks(bit));
        // One of a single letter always stands in one place.
        let words = lists.flat_map(|(_, w)| w.iter()).filter(|w| w.len() > 1);
        words.map(|w| (*w, term_hash(w))).collect()
    })
}

/// Whether `hash` is one of [`age_words`].
pub(crate) fn marks_an_age(hash: u64) -> bool {
    age_words().iter().any(|w| w.1 == hash)
}

/// Pairs worth a sorted index ([`near_index`]) rather than a scan: one
/// threshold for where the index is made and where it's read.
const PAIR_SCAN: usize = 64;

fn indexed(first: usize, second: usize) -> bool {
    first.saturating_mul(second) > PAIR_SCAN
}

/// The first `x` of `first`, in order, with a `y` of `second` within `w`
/// positions, and the first such `y`, in order. `near` is `second` as
/// [`near_index`] sorts it, made once per text for every rule that reads
/// it. No hashing: a binary search per `x`, and the window's positions.
fn nearest_pair(first: &[u32], second: &[u32], near: &[(u32, u32)], w: u32) -> Option<(u32, u32)> {
    if first.is_empty() || second.is_empty() {
        return None;
    }
    // Few enough to scan, or no index made: scan, so a missing index can
    // only cost time, never a pair.
    if !indexed(first.len(), second.len()) || near.is_empty() {
        return first.iter().find_map(|&x| {
            let y = second.iter().find(|&&y| x.abs_diff(y) <= w)?;
            Some((x, *y))
        });
    }
    first.iter().find_map(|&x| {
        let (lo, hi) = (x.saturating_sub(w), x.saturating_add(w));
        let from = near.partition_point(|&(y, _)| y < lo);
        let i = near[from..]
            .iter()
            .take_while(|&&(y, _)| y <= hi)
            .map(|&(_, i)| i)
            .min()?;
        Some((x, second[i as usize]))
    })
}

/// Whether a position of `sorted` is within `w` of `x`.
fn within(sorted: &[u32], x: u32, w: u32) -> bool {
    let from = sorted.partition_point(|&c| c < x.saturating_sub(w));
    sorted.get(from).is_some_and(|&c| c <= x.saturating_add(w))
}

/// Whether reading `item` as Adult can change a pattern rule's hit on
/// `s`: it isn't Adult, and a text has a minor age or a child-role term
/// within [`ADULT_WINDOW`] words of a sexual term (the Adult rules'
/// window, which holds the others').
fn wide_pair(item: &Item, s: &PatternSignals) -> bool {
    item.content_type != ContentType::Adult
        && !s.over
        && s.texts.iter().any(|(_, t)| {
            let near = if indexed(t.ages.len().max(t.roles.len()), t.sexual.len()) {
                near_index(&t.sexual)
            } else {
                Vec::new()
            };
            nearest_pair(&t.ages, &t.sexual, &near, ADULT_WINDOW).is_some()
                || nearest_pair(&t.roles, &t.sexual, &near, ADULT_WINDOW).is_some()
        })
}

/// [`lodestar_classify::counters_lowered`]'s cost per byte of the name
/// and of the largest file's name, in units of [`BUDGET`]: it lowercases
/// and splits both into words, looks each up in its lists and parses the
/// release name. Measured at about 50 ns a byte on the reference runner,
/// with a margin.
const LOOKUP_BYTE: u64 = 64;
/// Its cost per file: each file's size and extension are read.
const LOOKUP_FILE: u64 = 32;
/// Its cost per byte of every file's path: choosing the files a title is
/// read from looks at each folder and file name. Measured at about 7 ns a
/// byte of non-ASCII paths on this project's build host, with a margin.
const LOOKUP_PATH_BYTE: u64 = 10;
/// The file names a title may be parsed from (`effective::resolve`).
const LOOKUP_NAMES: usize = 3;

/// What looking up the Adult reading costs, in units of [`BUDGET`]:
/// [`wide_pair`]'s search ([`search_work`]) and the classifier's read:
/// every path's bytes, the name, the longest few file names standing in
/// for those a title is parsed from, and twice the longest folder or file
/// name standing in for the folders it may parse.
fn adult_lookup_work(item: &Item, s: &PatternSignals, most: bool) -> u64 {
    let mut names: Vec<usize> = Vec::with_capacity(LOOKUP_NAMES + 1);
    let (mut path_bytes, mut segment) = (0usize, 0usize);
    for f in item.files.iter().filter(|f| !f.padding) {
        for part in &f.path {
            path_bytes = path_bytes.saturating_add(part.len());
            segment = segment.max(part.len());
        }
        let n = f.name().len();
        let at = names.partition_point(|&m| m >= n);
        if at < LOOKUP_NAMES {
            names.insert(at, n);
            names.truncate(LOOKUP_NAMES);
        }
    }
    let parsed = item.name.len() + names.iter().sum::<usize>() + 2 * segment;
    let search: u64 = s.texts.iter().map(|(_, t)| search_work(t, most)).sum();
    (parsed as u64)
        .saturating_mul(LOOKUP_BYTE)
        .saturating_add((path_bytes as u64).saturating_mul(LOOKUP_PATH_BYTE))
        .saturating_add((item.files.len() as u64).saturating_mul(LOOKUP_FILE))
        .saturating_add(search)
}

fn rule_bit(r: CoreRule) -> u32 {
    CoreRule::ALL
        .iter()
        .position(|x| *x == r)
        .map_or(0, |i| 1 << i)
}

/// The pattern rules whose hits reading a torrent as Adult can add: the
/// Adult rules, and CS-2a and CS-4a, which CSX-2 doesn't cancel there.
pub(crate) const ADULT_READING_RULES: [CoreRule; 4] = [
    CoreRule::Cs2a,
    CoreRule::Cs4a,
    CoreRule::Cs5a,
    CoreRule::Cs5b,
];

/// One torrent's Adult lookup, shared by its two readings so the
/// classifier is asked at most once: what the joined reading's judging
/// cost in all, and the classifier's answer once asked.
#[derive(Debug, Default)]
pub(crate) struct AdultLookup {
    joined_work: std::cell::Cell<Option<u64>>,
    /// Ask wherever the lookup can change a hit, and charge what judging
    /// costs at most with any of the waiting entries applied
    /// (the engine's worst case).
    most: std::cell::Cell<bool>,
    answer: std::cell::OnceCell<bool>,
    /// Ask even where a switched-on rule already holds the torrent.
    always: std::cell::Cell<bool>,
    /// The core rules an exception releases for this torrent in the
    /// reading being judged (bits by [`CoreRule::ALL`]): their hits don't
    /// hold it ([`Core::holds`]).
    excepted: std::cell::Cell<u32>,
    /// What the joined reading found in the texts that read the same in
    /// both, for the earlier one.
    same: std::cell::RefCell<Option<Same>>,
    /// The earlier reading reads every text again, for comparison.
    #[cfg(test)]
    whole: std::cell::Cell<bool>,
    /// What the earlier reading's work was.
    #[cfg(test)]
    read_again: std::cell::Cell<u64>,
}

/// The joined reading's signals in the texts without a mark
/// ([`normalize::splits`]), which the earlier reading reads alike.
#[derive(Debug)]
struct Same {
    /// The words they were read without: only then are they the same.
    neutral: Neutral,
    /// In order, as [`PatternSignals::texts`] has them.
    texts: Vec<(Field, Signals)>,
    /// [`PatternSignals::explicit`], for these texts alone.
    explicit: bool,
    /// Which files the earlier reading reads again ([`marked`]).
    marked: Vec<bool>,
}

/// Which files' paths hold a mark ([`normalize::splits`]). A folder is
/// looked through once for the files in it, and a few are remembered.
fn marked(files: &[lodestar_classify::FileInfo]) -> Vec<bool> {
    let splits = |path: &[String]| normalize::splits(path.iter().map(String::as_str));
    let mut dirs_of: [(&[String], bool); FOLDERS] = [(&[], false); FOLDERS];
    let mut next = 0;
    files
        .iter()
        .map(|f| {
            let Some((name, dirs)) = f.path.split_last() else {
                return false;
            };
            let known = dirs_of.iter().find(|(d, _)| *d == dirs);
            let folder = known.map(|(_, marks)| *marks).unwrap_or_else(|| {
                dirs_of[next] = (dirs, splits(dirs));
                let marks = dirs_of[next].1;
                next = (next + 1) % FOLDERS;
                marks
            });
            folder || splits(std::slice::from_ref(name))
        })
        .collect()
}

impl AdultLookup {
    /// Asks wherever the lookup can change a hit, held or not.
    #[cfg(test)]
    pub(crate) fn ask_always(&self) {
        self.always.set(true);
    }

    /// From here on, asks and charges for any of the waiting entries.
    pub(crate) fn charge_most(&self) {
        self.most.set(true);
    }

    /// The core rules an exception releases for this torrent in the
    /// reading about to be judged.
    pub(crate) fn excepting(&self, rules: impl IntoIterator<Item = CoreRule>) {
        self.excepted
            .set(rules.into_iter().fold(0, |m, r| m | rule_bit(r)));
    }

    /// Records the joined reading's work, read again from stored signals.
    pub(crate) fn joined(&self, s: &PatternSignals) {
        if !s.over {
            self.joined_work.set(Some(s.work));
        }
    }

    fn answer(&self, item: &Item) -> bool {
        *self
            .answer
            .get_or_init(|| lodestar_classify::counters_lowered(item.name, item.files))
    }
}

/// `second`'s positions with their index in it, sorted, for
/// [`nearest_pair`].
fn near_index(second: &[u32]) -> Vec<(u32, u32)> {
    let mut near: Vec<(u32, u32)> = second
        .iter()
        .enumerate()
        .map(|(i, &y)| (y, i as u32))
        .collect();
    near.sort_unstable();
    near
}

/// What judging signals costs ([`Core::judge`]), in units of
/// [`BUDGET`], whatever the content type: each text kept for the rules,
/// and each rule's search for a pair, as Adult reads them (two rules for
/// each of ages and roles). Where [`indexed`], sorting the sexual terms
/// and a binary search for each age or role; otherwise a scan of each
/// pair. `most`: with any of the waiting entries applied, at most.
fn pairing_work(texts: &[(Field, Signals)], most: bool) -> u64 {
    /// A text kept for the rules: its signals, and each rule's look.
    const TEXT: u64 = 120;
    /// A signal kept.
    const SIGNAL: u64 = 2;
    /// A step of a sort or search.
    const STEP: u64 = 1;
    texts
        .iter()
        .map(|(_, s)| {
            let firsts = (s.ages.len() + s.roles.len()) as u64;
            let kept = firsts
                + (s.sexual.len() + s.codes.len() + s.context.len()) as u64
                + if most { u64::from(s.no_context) } else { 0 };
            TEXT + kept * SIGNAL + search_work(s, most) * STEP
        })
        .fold(0, u64::saturating_add)
}

/// Sorting a text's sexual terms where [`indexed`] and searching them for
/// a pair with each age and role, twice (two rules each): steps of
/// [`pairing_work`]. `most`: the most it takes with any of the signals
/// left out.
fn search_work(s: &Signals, most: bool) -> u64 {
    let log2 = |n: usize| u64::from(usize::BITS - n.leading_zeros());
    let firsts = (s.ages.len() + s.roles.len()) as u64;
    let sexual = s.sexual.len();
    let scan = 2 * firsts * sexual as u64;
    if indexed(s.ages.len().max(s.roles.len()), sexual) {
        let index = sexual as u64 * log2(sexual) + 2 * firsts * (log2(sexual) + 1);
        // A scan has at most [`PAIR_SCAN`] pairs of ages, and of roles.
        let scanned = if most { 4 * PAIR_SCAN as u64 } else { 0 };
        index.max(scanned.min(scan))
    } else {
        scan
    }
}

/// The signals of a torrent's name (first) and files, as the pattern
/// rules read them ([`Core::pattern_signals`]).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(crate) struct PatternSignals {
    texts: Vec<(Field, Signals)>,
    /// A file's path holds a sexual term: the files are explicit, so
    /// CSX-2 cancels nothing.
    explicit: bool,
    /// The classifier would class the torrent as Adult but for counter
    /// words ([`lodestar_classify::counters_lowered`]): the pattern rules
    /// read it as Adult. Looked up only where it can change a hit
    /// ([`wide_pair`]).
    adult_reading: bool,
    /// The pattern rules' hits for the content type given, where judged
    /// before the lookup to see whether a switched-on rule already holds
    /// the torrent ([`Core::holds`]).
    found: Option<(ContentType, Vec<Hit>)>,
    /// The read passed the budget: the torrent is too large to judge
    /// (CS-0a), and `texts` are empty.
    over: bool,
    /// The read's work and judging its signals' ([`pairing_work`]), in
    /// units of [`BUDGET`]; zero where it's over.
    work: u64,
    /// A text reads differently in the earlier reading
    /// ([`Core::pattern_hits_split`]).
    marks: bool,
    /// `explicit`, for the files without a mark alone. Only where `marks`.
    same_explicit: bool,
    /// Which files' paths hold a mark. Empty where none does.
    marked: Vec<bool>,
}

/// What one text (the name or a file path) contains.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Signals {
    ages: Vec<u32>,
    sexual: Vec<u32>,
    roles: Vec<u32>,
    codes: Vec<u32>,
    /// Educational and medical context words (CSX-2), in token order.
    context: Vec<u32>,
    /// Context words left out ([`Neutral::no_context`]).
    no_context: u32,
}

impl Signals {
    /// Anything a file-level rule could fire on.
    fn paired(&self) -> bool {
        !(self.ages.is_empty() && self.roles.is_empty() && self.codes.is_empty())
    }
}

/// A torrent's text as hashed tokens (§20.4): how the core's fixtures and
/// the false-positive examples you create are stored, with no names.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    pub name: Vec<Token>,
    pub files: Vec<Vec<Token>>,
    pub content_type: ContentType,
}

impl Fixture {
    /// With the extra tokens, which the core judges by.
    pub fn of(name: &str, paths: &[&str], content_type: ContentType) -> Fixture {
        let mut n = Vec::new();
        normalize::all_tokens(name, &mut n);
        let files = paths
            .iter()
            .map(|p| {
                let mut t = Vec::new();
                normalize::all_tokens(p, &mut t);
                t
            })
            .collect();
        Fixture {
            name: n,
            files,
            content_type,
        }
    }

    /// The stored form (`filter_fixtures.tokens`): a version byte, the
    /// content type, the file count (u16), then each text (name first) as
    /// a token count (u32) and its tokens (pos u32, hash u64, num u16,
    /// `u16::MAX` for none), little-endian. Hashes only: no names.
    pub fn encode(&self) -> Vec<u8> {
        let files = &self.files[..self.files.len().min(MAX_FIXTURE_FILES)];
        let mut out = vec![FIXTURE_V1, self.content_type.code()];
        out.extend_from_slice(&(files.len() as u16).to_le_bytes());
        for text in std::iter::once(&self.name).chain(files) {
            let kept = text.len().min(MAX_FIXTURE_TOKENS);
            out.extend_from_slice(&(kept as u32).to_le_bytes());
            // Where there are more, the first reading's before the extra ones.
            let cut = kept < text.len();
            let first = text.iter().filter(|t| !cut || !t.extra());
            let extra = text.iter().filter(|t| cut && t.extra());
            for t in first.chain(extra).take(kept) {
                out.extend_from_slice(&t.pos.to_le_bytes());
                out.extend_from_slice(&t.hash.to_le_bytes());
                out.extend_from_slice(&t.stored().to_le_bytes());
            }
        }
        out
    }

    /// Reads [`Fixture::encode`]'s form; `None` for anything else.
    pub fn decode(bytes: &[u8]) -> Option<Fixture> {
        let mut r = bytes;
        let mut take = |n: usize| -> Option<&[u8]> {
            let (head, rest) = r.split_at_checked(n)?;
            r = rest;
            Some(head)
        };
        if take(1)? != [FIXTURE_V1] {
            return None;
        }
        let content_type = ContentType::from_code(take(1)?[0])?;
        let files = u16::from_le_bytes(take(2)?.try_into().ok()?) as usize;
        if files > MAX_FIXTURE_FILES {
            return None;
        }
        let mut texts = Vec::with_capacity(files + 1);
        for _ in 0..=files {
            let n = u32::from_le_bytes(take(4)?.try_into().ok()?) as usize;
            if n > MAX_FIXTURE_TOKENS {
                return None;
            }
            let mut text = Vec::with_capacity(n);
            for _ in 0..n {
                let t = take(14)?;
                let num = u16::from_le_bytes([t[12], t[13]]);
                text.push(Token {
                    pos: u32::from_le_bytes(t[0..4].try_into().ok()?),
                    hash: u64::from_le_bytes(t[4..12].try_into().ok()?),
                    kind: Kind::from_stored(num),
                });
            }
            texts.push(text);
        }
        if !r.is_empty() {
            return None;
        }
        let name = texts.remove(0);
        Some(Fixture {
            name,
            files: texts,
            content_type,
        })
    }
}

const FIXTURE_V1: u8 = 1;
/// Tokens kept per text of a stored fixture.
pub const MAX_FIXTURE_TOKENS: usize = 4096;
/// Files kept in a stored fixture (its file count is a `u16`).
pub const MAX_FIXTURE_FILES: usize = 1_000;

#[derive(Debug, Clone)]
pub struct Core {
    lists: Lists,
    lexicon: IdMap<u16>,
    pub cs: CsList,
    pub switches: Switches,
}

impl Core {
    pub fn new(lists: Lists, cs: CsList, switches: Switches) -> Core {
        Core {
            lexicon: lexicon(&lists),
            lists,
            cs,
            switches,
        }
    }

    pub fn lists(&self) -> &Lists {
        &self.lists
    }

    /// Replaces the term lists (an import, or your own additions).
    pub fn set_lists(&mut self, lists: Lists) {
        self.lexicon = lexicon(&lists);
        self.lists = lists;
    }

    fn flags(&self, t: &Token) -> u16 {
        if t.num().is_some() {
            return 0;
        }
        let f = self.lexicon.get(&t.hash).copied().unwrap_or(0);
        match t.kind {
            // Before a number, or the first of two words after one.
            Kind::ExtraEnd(_) => (f & BEFORE) | if f & AFTER_FIRST != 0 { AFTER_SPLIT } else { 0 },
            _ if t.extra() => f & EVIDENCE,
            _ => f,
        }
    }

    /// The first hit of a switched-on rule, in evaluation order. A floor
    /// hit is final, so the text isn't read at all.
    pub fn verdict(&self, item: &Item) -> Option<Hit> {
        self.verdict_in(item, &AdultLookup::default())
    }

    /// [`Core::verdict`] with `lookup` for both readings.
    fn verdict_in(&self, item: &Item, lookup: &AdultLookup) -> Option<Hit> {
        if let Some(hit) = self.floor(item) {
            return Some(hit);
        }
        let none = Neutral::default();
        let first = |hits: Vec<Hit>| hits.into_iter().find(|h| h.on);
        let (joined, marks) = self.patterns_in(item, &none, None, lookup);
        if too_large_read(&joined) {
            return first(joined);
        }
        let hit = first(joined);
        // The earlier reading's hit wins a tie, so its rule and evidence
        // stay as they were.
        match self.pattern_hits_split_in(item, &none, marks, lookup) {
            Some(split) => stronger(first(split), hit),
            None => hit,
        }
    }

    /// What this core's reading and judging `item` whole costs, in units
    /// of [`BUDGET`], or `None` where it's past the budget: [`read_cost`]
    /// and judging the signals it finds. For tests and the budget's bench.
    #[doc(hidden)]
    pub fn read_cost(&self, item: &Item) -> Option<u64> {
        if past_budget_unread(item) {
            return None;
        }
        let s = self.pattern_signals(item, &Neutral::default(), None);
        (!s.over).then_some(s.work)
    }

    /// Whether this core holds `item` as too large to judge (CS-0a):
    /// [`too_large`], or judging what it reads passes the budget.
    pub fn too_large(&self, item: &Item) -> bool {
        too_large(item) || self.read_cost(item).is_none()
    }

    /// The locked rules that read no words (CS-1a/1b, CS-8a, and CS-0a for
    /// a torrent too large to judge): final when one hits.
    pub fn floor_hit(&self, item: &Item) -> Option<Hit> {
        self.floor(item)
    }

    /// Every pattern rule's hit, switched on or not. `neutral` words are
    /// ignored as evidence (CSX-5 *Neutralize term*, §20.5.5).
    ///
    /// A text that holds a character matching once read as a word break
    /// is read both ways (`Core::pattern_hits_split`), and this has the
    /// hits of both, the earlier reading's first: a rule hits if it hits
    /// in either reading.
    pub fn pattern_hits(&self, item: &Item, neutral: &Neutral) -> Vec<Hit> {
        let lookup = AdultLookup::default();
        let (joined, marks) = self.patterns_in(item, neutral, None, &lookup);
        if too_large_read(&joined) {
            return joined;
        }
        match self.pattern_hits_split_in(item, neutral, marks, &lookup) {
            Some(mut hits) => {
                hits.extend(joined);
                hits
            }
            None => joined,
        }
    }

    /// The hits of the earlier reading, with the characters
    /// [`Tokenizer::splitting`] names as word breaks, where `marks` (the
    /// joined reading found one in the name or a path); `None` otherwise,
    /// when both readings are the same. Read with the thread's tokenizer
    /// for that reading ([`normalize::with_splitting`]).
    #[cfg(test)]
    pub(crate) fn pattern_hits_split(
        &self,
        item: &Item,
        neutral: &Neutral,
        marks: bool,
    ) -> Option<Vec<Hit>> {
        self.pattern_hits_split_in(item, neutral, marks, &AdultLookup::default())
    }

    /// [`Core::pattern_hits_split`], sharing `lookup` with the joined
    /// reading, which judged first: the classifier is asked here only if
    /// the joined reading didn't ask it, and the joined reading's work and
    /// the lookup's stay within the budget, or the torrent is too large to
    /// judge.
    pub(crate) fn pattern_hits_split_in(
        &self,
        item: &Item,
        neutral: &Neutral,
        marks: bool,
        lookup: &AdultLookup,
    ) -> Option<Vec<Hit>> {
        if !marks {
            return None;
        }
        let same = lookup.same.borrow();
        let same = same.as_ref().filter(|s| s.neutral == *neutral);
        #[cfg(test)]
        let same = same.filter(|_| !lookup.whole.get());
        let (s, over, read) = normalize::with_splitting(|tok| {
            tok.meter(budget());
            let mut scratch = Scratch::default();
            let s = self.patterns_with(tok, &mut scratch, item, neutral, None, same);
            (s, tok.over(), tok.work())
        });
        #[cfg(test)]
        lookup.read_again.set(read);
        if over {
            // Past the budget by itself, or a text of it at the token cap:
            // it isn't read whole, so the torrent is too large to judge.
            return Some(vec![self.too_large_hit()]);
        }
        let mut s = s;
        if self.asks(item, &mut s, lookup) {
            // The reading that asks first is charged; for any of the
            // waiting entries, each reading is.
            let most = lookup.most.get();
            if lookup.answer.get().is_none() || most {
                // The joined reading's work where it was judged; where it
                // wasn't (something above the core settled it), this
                // reading's own.
                let before = lookup
                    .joined_work
                    .get()
                    .unwrap_or_else(|| read.saturating_add(pairing_work(&s.texts, most)));
                if before.saturating_add(adult_lookup_work(item, &s, most)) > budget() {
                    return Some(vec![self.too_large_hit()]);
                }
            }
            s.adult_reading = lookup.answer(item);
        }
        Some(self.judge_signals(&s, item.content_type))
    }

    /// The floor's verdict on bare hashes, before anything is fetched.
    pub fn blocked_hash(&self, hashes: &[[u8; 20]]) -> Option<Hit> {
        self.floor(&Item {
            hashes,
            name: "",
            files: &[],
            content_type: ContentType::Other,
        })
    }

    /// Every rule's hit, switched on or not (for previews and the review
    /// queue). Its first switched-on hit is [`Core::verdict`].
    ///
    /// A text that holds a character the matching once read as a word
    /// break is read both ways, as the verdict reads it
    /// (docs/decisions/2026-11-02-F-hits-two-readings.md): the earlier
    /// reading's hits first, then the joined reading's for rules it
    /// didn't hit. Where the joined reading's first switched-on hit is
    /// stronger, and so is the verdict, it leads.
    pub fn hits(&self, item: &Item) -> Vec<Hit> {
        self.hits_in(item, &AdultLookup::default())
    }

    /// [`Core::hits`] with `lookup` for both readings.
    fn hits_in(&self, item: &Item, lookup: &AdultLookup) -> Vec<Hit> {
        let mut hits: Vec<Hit> = self.floor(item).into_iter().collect();
        if too_large_read(&hits) {
            return hits;
        }
        let none = Neutral::default();
        let (joined, marks) = self.patterns_in(item, &none, None, lookup);
        if too_large_read(&joined) {
            hits.extend(joined);
            return hits;
        }
        match self.pattern_hits_split_in(item, &none, marks, lookup) {
            Some(split) => hits.extend(both_readings(split, joined)),
            None => hits.extend(joined),
        }
        hits
    }

    fn hit(&self, rule: CoreRule, evidence: Vec<Evidence>) -> Hit {
        Hit {
            rule,
            action: rule.action(),
            on: self.switches.is_on(rule),
            evidence,
        }
    }

    fn floor(&self, item: &Item) -> Option<Hit> {
        let mut best: Option<Origin> = None;
        for h in item.hashes {
            match (self.cs.hash(h), best) {
                (Some(o), None) | (Some(o), Some(Origin::Imported)) => best = Some(o),
                _ => {}
            }
        }
        if let Some(o) = best {
            return Some(self.hit(o.rule(), vec![Evidence::Hash(o)]));
        }
        // A key matches the signature, or the one the padding flags alone
        // give where that differs.
        let key =
            |p: Option<PayloadSig>| p.is_some_and(|p| p.specific && self.cs.sigs.contains(&p.sig));
        let payload = (!self.cs.sigs.is_empty()
            && (key(payload_sig(item.files)) || key(payload_sig_by_flags(item.files))))
        .then(|| self.hit(CoreRule::Cs8a, vec![Evidence::Payload]));
        // A torrent past the budget is held whole, before any of its text
        // is read.
        payload.or_else(|| past_budget_unread(item).then(|| self.too_large_hit()))
    }

    /// Each token's lexicon flags, appended to `out`.
    fn flags_of(&self, tokens: &[Token], out: &mut Vec<u16>) {
        out.extend(tokens.iter().map(|t| self.flags(t)));
    }

    /// The signals in one text, from its tokens and their flags. `table`
    /// is scratch space: per position, the flags of every token there. A
    /// stored fixture can carry any positions, so sparse ones are scanned.
    fn signals(
        &self,
        tokens: &[Token],
        flags: &[u16],
        neutral: &Neutral,
        table: &mut Vec<u16>,
    ) -> Signals {
        let mut s = Signals::default();
        let any = flags.iter().fold(0, |any, f| any | f);
        if any == 0 {
            return s;
        }
        let end = tokens.iter().map(|t| t.pos as usize + 3).max().unwrap_or(0);
        let dense = end <= DENSE_POSITIONS.max(tokens.len().saturating_mul(4));
        table.clear();
        if dense {
            table.resize(end, 0);
            for (t, f) in tokens.iter().zip(flags) {
                table[t.pos as usize] |= f;
            }
        }
        let at = |pos: u32, bit: u16| {
            if dense {
                table.get(pos as usize).is_some_and(|f| f & bit != 0)
            } else {
                tokens
                    .iter()
                    .zip(flags)
                    .any(|(t, f)| t.pos == pos && f & bit != 0)
            }
        };
        // Where a first word of two starts that ends right before the second.
        let mut split = Vec::new();
        if any & AFTER_SPLIT != 0 {
            for (t, _) in tokens
                .iter()
                .zip(flags)
                .filter(|(_, f)| **f & AFTER_SPLIT != 0)
            {
                if let Kind::ExtraEnd(after) = t.kind
                    && at(t.pos.saturating_add(1), AFTER_SECOND)
                {
                    split.push(t.pos.saturating_add_signed(-i32::from(after)));
                }
            }
            split.sort_unstable();
        }
        for (t, &f) in tokens.iter().zip(flags) {
            if let Some(n) = t.num() {
                // CSX-4: only 1 to 17 can be a minor age.
                // A position's own numbers come one after another, so it's
                // listed once for them. An extra one can list it again,
                // which changes nothing.
                if !MINOR_AGES.contains(&n) || s.ages.last() == Some(&t.pos) {
                    continue;
                }
                let before = t.pos.checked_sub(1);
                // CSX-3: a number after a rating system is a rating,
                // unless an age marker follows it.
                let after = at(t.pos.saturating_add(1), AFTER)
                    || (at(t.pos.saturating_add(1), AFTER_FIRST)
                        && at(t.pos.saturating_add(2), AFTER_SECOND))
                    || split.binary_search(&t.pos.saturating_add(1)).is_ok();
                let rated = !after && before.is_some_and(|b| at(b, RATING));
                let marked = after || before.is_some_and(|b| at(b, BEFORE));
                if marked && !rated {
                    s.ages.push(t.pos);
                }
                continue;
            }
            if f == 0 || (!neutral.words.is_empty() && !t.extra() && neutral.words.contains(t.hash))
            {
                continue;
            }
            if f & SEXUAL != 0 {
                s.sexual.push(t.pos);
            }
            if f & ROLE != 0 {
                s.roles.push(t.pos);
            }
            if f & CODE != 0 {
                s.codes.push(t.pos);
            }
            if f & CONTEXT != 0 && s.context.last() != Some(&t.pos) {
                if neutral.no_context.contains(t.hash) {
                    s.no_context += 1;
                } else {
                    s.context.push(t.pos);
                }
            }
        }
        s
    }

    /// The joined reading's hits, and whether a text reads differently
    /// in the earlier one.
    #[cfg(test)]
    fn patterns(
        &self,
        item: &Item,
        neutral: &Neutral,
        read: Option<normalize::Read>,
    ) -> (Vec<Hit>, bool) {
        self.patterns_in(item, neutral, read, &AdultLookup::default())
    }

    /// [`Core::patterns`], sharing `lookup` with the earlier reading.
    fn patterns_in(
        &self,
        item: &Item,
        neutral: &Neutral,
        read: Option<normalize::Read>,
        lookup: &AdultLookup,
    ) -> (Vec<Hit>, bool) {
        let s = self.pattern_signals_in(item, neutral, read, lookup);
        (self.judge_signals(&s, item.content_type), s.marks)
    }

    /// The pattern rules' hits on signals [`Core::pattern_signals`] read,
    /// for a torrent of `content_type`: what the core's own reading of it
    /// finds, the content type being the only part of the item the rules
    /// read after the signals. A torrent read again as Adult reuses its
    /// signals so (`engine::Adult`).
    pub(crate) fn judge_signals(&self, s: &PatternSignals, content_type: ContentType) -> Vec<Hit> {
        if s.over {
            return vec![self.too_large_hit()];
        }
        if s.adult_reading {
            return self.judge(&s.texts, s.explicit, ContentType::Adult);
        }
        match &s.found {
            Some((found, hits)) if *found == content_type => hits.clone(),
            _ => self.judge(&s.texts, s.explicit, content_type),
        }
    }

    /// Whether this reading asks the classifier for the Adult reading:
    /// it can change a hit ([`wide_pair`]), and no switched-on rule
    /// already holds the torrent as strongly as the Adult reading could
    /// ([`Core::holds`]), unless `lookup` asks always. The hits judged to
    /// see are kept in `s`.
    fn asks(&self, item: &Item, s: &mut PatternSignals, lookup: &AdultLookup) -> bool {
        if !wide_pair(item, s) {
            return false;
        }
        if lookup.always.get() || lookup.most.get() {
            return true;
        }
        let hits = self.judge(&s.texts, s.explicit, item.content_type);
        let excepted = lookup.excepted.get();
        let held = self.holds(hits.iter().filter(|h| excepted & rule_bit(h.rule) == 0));
        s.found = Some((item.content_type, hits));
        !held
    }

    /// Whether a switched-on hit in `hits` acts at least as strongly as
    /// any hit the Adult reading can add ([`ADULT_READING_RULES`]).
    fn holds<'h>(&self, mut hits: impl Iterator<Item = &'h Hit>) -> bool {
        let strongest = ADULT_READING_RULES
            .iter()
            .map(|r| r.action())
            .max()
            .unwrap_or(Action::Drop);
        hits.any(|h| h.on && h.action >= strongest)
    }

    /// CS-0a's hit: the torrent is too large to judge.
    pub(crate) fn too_large_hit(&self) -> Hit {
        self.hit(CoreRule::Cs0a, Vec::new())
    }

    /// What the name and each file path hold, as the pattern rules read
    /// it: the same whatever the torrent's content type. `read`: the
    /// item's name and paths already in tokens, reused where it reads the
    /// same as the core would.
    pub(crate) fn pattern_signals(
        &self,
        item: &Item,
        neutral: &Neutral,
        read: Option<normalize::Read>,
    ) -> PatternSignals {
        self.pattern_signals_in(item, neutral, read, &AdultLookup::default())
    }

    /// [`Core::pattern_signals`], recording its work and the classifier's
    /// answer, where it asks, in `lookup` for the earlier reading
    /// ([`Core::pattern_hits_split_in`]).
    pub(crate) fn pattern_signals_in(
        &self,
        item: &Item,
        neutral: &Neutral,
        read: Option<normalize::Read>,
        lookup: &AdultLookup,
    ) -> PatternSignals {
        thread_local! {
            // Kept per thread: its buffers carry over between torrents.
            static READ: std::cell::RefCell<ReadBufs> = Default::default();
        }
        // The thread's tokenizer, whose word plans keyword entries' pass
        // over the same torrent just made (`normalize::with_tokenizer`).
        let judge = |read: normalize::Read| {
            let over = |marks| PatternSignals {
                texts: Vec::new(),
                explicit: false,
                adult_reading: false,
                found: None,
                over: true,
                work: 0,
                marks,
                same_explicit: false,
                marked: Vec::new(),
            };
            if read.over {
                return over(read.marks);
            }
            let mut s = normalize::with_tokenizer(|tok| {
                SCRATCH.with(|s| match s.try_borrow_mut() {
                    Ok(mut scratch) => {
                        let s =
                            self.patterns_with(tok, &mut scratch, item, neutral, Some(read), None);
                        scratch.trim();
                        s
                    }
                    Err(_) => self.patterns_with(
                        tok,
                        &mut Scratch::default(),
                        item,
                        neutral,
                        Some(read),
                        None,
                    ),
                })
            });
            s.marks = read.marks;
            // Judging the signals counts too, in both readings where the
            // earlier one is read: the torrent is read whole only if it's
            // judged within the budget. Twice this reading's is enough:
            // the earlier reading's signals come from the same text, and
            // the meter already bounds its tokens with this reading's.
            let readings = if read.marks { 2 } else { 1 };
            let most = lookup.most.get();
            s.work = read
                .work
                .saturating_add(pairing_work(&s.texts, most).saturating_mul(readings));
            let alone = s.work;
            let ask = self.asks(item, &mut s, lookup);
            if ask {
                s.work = s.work.saturating_add(adult_lookup_work(item, &s, most));
            }
            if s.work > budget() {
                return over(read.marks);
            }
            // Without the lookup's own: the earlier reading charges it where
            // this one didn't ask, or where each does.
            lookup.joined_work.set(Some(alone));
            if read.marks {
                let same = |field: &Field| match field {
                    Field::Name => !normalize::splits([item.name]),
                    Field::File(i) => !s.marked[*i as usize],
                };
                *lookup.same.borrow_mut() = Some(Same {
                    neutral: neutral.clone(),
                    texts: s.texts.iter().filter(|(f, _)| same(f)).cloned().collect(),
                    explicit: s.same_explicit,
                    marked: s.marked.clone(),
                });
            }
            s.adult_reading = ask && lookup.answer(item);
            s
        };
        if let Some(read) = read {
            return judge(read);
        }
        // Read whole, metered, as an entry's read of the torrent would be.
        READ.with(|r| match r.try_borrow_mut() {
            Ok(mut bufs) => {
                let s = judge(bufs.read(item));
                bufs.trim();
                s
            }
            Err(_) => judge(ReadBufs::default().read(item)),
        })
    }

    fn patterns_with(
        &self,
        tok: &mut Tokenizer,
        scratch: &mut Scratch,
        item: &Item,
        neutral: &Neutral,
        read: Option<normalize::Read>,
        same: Option<&Same>,
    ) -> PatternSignals {
        let Scratch {
            tokens,
            flags,
            at,
            folders,
        } = scratch;
        // The read has a path for each file, in order: a filter on either
        // side would misalign them.
        debug_assert!(
            read.is_none_or(|r| r.apart.len() == item.files.len()),
            "the read's paths don't match the files"
        );
        tokens.clear();
        flags.clear();
        // Which files the earlier reading reads again: known by it, and
        // worked out by the joined one where there are any.
        let found_marked = match read {
            Some(r) if r.marks => marked(item.files),
            _ => Vec::new(),
        };
        let marked = same.map_or(&found_marked, |s| &s.marked);
        let mut known_texts = same.map_or(&[][..], |s| &s.texts).iter().peekable();
        let name = known_texts.next_if(|(f, _)| *f == Field::Name);
        let mut texts = vec![match name {
            Some(known) => known.clone(),
            None => {
                match read {
                    Some(r) => tokens.extend_from_slice(r.name()),
                    None => tok.text(item.name, tokens),
                }
                self.flags_of(tokens, flags);
                (Field::Name, self.signals(tokens, flags, neutral, at))
            }
        }];
        let mut explicit = same.is_some_and(|s| s.explicit);
        let mut same_explicit = false;
        // Files in one folder share its tokens, and a few folders are
        // remembered: a season's episodes and subtitles alternate
        // between two.
        let mut dirs_of: [&[String]; FOLDERS] = [&[]; FOLDERS];
        let mut known = 0;
        let mut next = 0;
        for (i, f) in item.files.iter().enumerate() {
            // Every path, a padding file's too: the torrent marks a file
            // padding, and its path is shown like any other.
            let Some((name, dirs)) = f.path.split_last() else {
                continue;
            };
            // Judged already, and the same as judged here.
            if same.is_some() && !marked[i] {
                texts.extend(
                    known_texts
                        .next_if(|(k, _)| *k == Field::File(i as u32))
                        .cloned(),
                );
                continue;
            }
            // Read already, and the same as read here: the tokens of the
            // path's segments read apart.
            if let Some(path) = read.and_then(|r| r.path(i)) {
                // `tokens` and `flags` still hold the text before, flag for
                // flag: the tokens this path starts with alike (its folder,
                // as a rule) keep theirs, so only the rest are looked up.
                let same = tokens.iter().zip(path).take_while(|(a, b)| a == b).count();
                tokens.truncate(same);
                flags.truncate(same);
                tokens.extend_from_slice(&path[same..]);
                self.flags_of(&path[same..], flags);
                let s = self.signals(tokens, flags, neutral, at);
                let found = !s.sexual.is_empty();
                explicit |= found;
                same_explicit |= found && marked.get(i) == Some(&false);
                if s.paired() {
                    texts.push((Field::File(i as u32), s));
                }
                continue;
            }
            let slot = match dirs_of[..known].iter().position(|d| *d == dirs) {
                Some(slot) => slot,
                None => {
                    let slot = if known < FOLDERS {
                        known += 1;
                        known - 1
                    } else {
                        let slot = next;
                        next = (next + 1) % FOLDERS;
                        slot
                    };
                    if folders.len() <= slot {
                        folders.resize_with(slot + 1, Folder::default);
                    }
                    let d = &mut folders[slot];
                    dirs_of[slot] = dirs;
                    d.tokens.clear();
                    d.flags.clear();
                    tok.path(dirs, &mut d.tokens);
                    d.end = tok.pos();
                    self.flags_of(&d.tokens, &mut d.flags);
                    slot
                }
            };
            let d = &folders[slot];
            tokens.clear();
            tokens.extend_from_slice(&d.tokens);
            tok.continue_path(&[name], tokens, 0, d.end);
            flags.clear();
            flags.extend_from_slice(&d.flags);
            self.flags_of(&tokens[d.tokens.len()..], flags);
            let s = self.signals(tokens, flags, neutral, at);
            let found = !s.sexual.is_empty();
            explicit |= found;
            same_explicit |= found && marked.get(i) == Some(&false);
            if s.paired() {
                texts.push((Field::File(i as u32), s));
            }
        }
        PatternSignals {
            texts,
            explicit,
            adult_reading: false,
            found: None,
            over: false,
            work: 0,
            marks: false,
            same_explicit,
            marked: found_marked,
        }
    }

    /// Every pattern rule's hit on a hashed fixture (§20.4): the fixture
    /// stands in for the torrent's text.
    pub fn fixture_hits(&self, f: &Fixture) -> Vec<Hit> {
        let none = Neutral::default();
        let (mut at, mut flags) = (Vec::new(), Vec::new());
        let mut signals = |tokens: &[Token]| {
            flags.clear();
            self.flags_of(tokens, &mut flags);
            self.signals(tokens, &flags, &none, &mut at)
        };
        let mut texts = vec![(Field::Name, signals(&f.name))];
        for (i, tokens) in f.files.iter().enumerate().take(MAX_FIXTURE_FILES) {
            texts.push((Field::File(i as u32), signals(tokens)));
        }
        let explicit = texts[1..].iter().any(|(_, s)| !s.sexual.is_empty());
        self.judge(&texts, explicit, f.content_type)
    }

    /// The pattern rules over the signals of the name (first) and files.
    /// `explicit`: a file's path holds a sexual term.
    fn judge(
        &self,
        texts: &[(Field, Signals)],
        explicit: bool,
        content_type: ContentType,
    ) -> Vec<Hit> {
        let adult = content_type == ContentType::Adult;
        // CSX-2: educational or medical context words in the name, outside
        // Adult, with no file holding a sexual term. Sorted, for
        // [`within`].
        let context: Vec<u32> = if adult || explicit {
            Vec::new()
        } else {
            let mut c = texts[0].1.context.clone();
            c.sort_unstable();
            c.dedup();
            c
        };
        let ages: fn(&Signals) -> &[u32] = |s| &s.ages;
        let roles: fn(&Signals) -> &[u32] = |s| &s.roles;
        let age = |field, pos| Evidence::MinorAge { field, pos };
        let role = |field, pos| Evidence::ChildRole { field, pos };
        // Each text's sexual terms sorted once, for every rule that pairs
        // them; only where a pair is possible and too many to scan, so most
        // torrents build nothing.
        let wanted = |s: &Signals| indexed(s.ages.len().max(s.roles.len()), s.sexual.len());
        let near: Vec<Vec<(u32, u32)>> = if texts.iter().any(|(_, s)| wanted(s)) {
            texts
                .iter()
                .map(|(_, s)| {
                    if wanted(s) {
                        near_index(&s.sexual)
                    } else {
                        Vec::new()
                    }
                })
                .collect()
        } else {
            Vec::new()
        };
        let p = |rule, w, first, evidence, context| {
            self.pair(texts, &near, context, rule, w, first, evidence)
        };
        let mut hits = Vec::new();
        // An age is never cancelled by context.
        hits.extend(p(CoreRule::Cs2a, WINDOW, ages, age, &[]));
        hits.extend(self.code(texts, CoreRule::Cs3a));
        hits.extend(self.code(texts, CoreRule::Cs3b));
        hits.extend(p(CoreRule::Cs4a, WINDOW, roles, role, &context));
        if adult {
            hits.extend(p(CoreRule::Cs5a, ADULT_WINDOW, roles, role, &[]));
            hits.extend(p(CoreRule::Cs5b, ADULT_WINDOW, ages, age, &[]));
        }
        hits
    }

    /// The first text with a `first` signal within `w` words of a sexual
    /// term. In the name, a `first` signal within [`WINDOW`] words of a
    /// `context` position (sorted) is skipped (CSX-2).
    #[allow(clippy::too_many_arguments)]
    fn pair(
        &self,
        texts: &[(Field, Signals)],
        near: &[Vec<(u32, u32)>],
        context: &[u32],
        rule: CoreRule,
        w: u32,
        first: fn(&Signals) -> &[u32],
        evidence: fn(Field, u32) -> Evidence,
    ) -> Option<Hit> {
        texts.iter().enumerate().find_map(|(i, (field, s))| {
            let near = near.get(i).map_or(&[][..], Vec::as_slice);
            let (x, y) = if *field == Field::Name && !context.is_empty() {
                let kept: Vec<u32> = first(s)
                    .iter()
                    .copied()
                    .filter(|&x| !within(context, x, WINDOW))
                    .collect();
                nearest_pair(&kept, &s.sexual, near, w)?
            } else {
                nearest_pair(first(s), &s.sexual, near, w)?
            };
            let sexual = Evidence::Sexual {
                field: *field,
                pos: y,
            };
            Some(self.hit(rule, vec![evidence(*field, x), sexual]))
        })
    }

    /// CS-3a reads the name, CS-3b the file paths.
    fn code(&self, texts: &[(Field, Signals)], rule: CoreRule) -> Option<Hit> {
        let files = rule == CoreRule::Cs3b;
        texts
            .iter()
            .filter(|(field, _)| matches!(field, Field::File(_)) == files)
            .find_map(|(field, s)| {
                let pos = *s.codes.first()?;
                Some(self.hit(rule, vec![Evidence::Code { field: *field, pos }]))
            })
    }
}

#[cfg(test)]
mod newly_held_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::normalize::tests::{digits_for_letters, spellings};
    use crate::normalize::{EXTRAS, Extras};
    use proptest::prelude::*;

    /// The store never expires the hold of a torrent too large to judge.
    #[test]
    fn the_stores_kept_rules_are_cs0a() {
        assert_eq!(lodestar_store::KEPT_RULES, [CoreRule::Cs0a.id()]);
    }

    /// The store keeps the floor's rule ids for the purge (§20.9).
    #[test]
    fn the_stores_floor_rules_are_the_floor() {
        let floor: Vec<&str> = CoreRule::ALL
            .iter()
            .filter(|r| r.floor())
            .map(|r| r.id())
            .collect();
        assert_eq!(floor, lodestar_store::FLOOR_RULES);
    }

    fn core() -> Core {
        let lists = Lists {
            sexual: TermSet::of(&["lexa"]),
            child_roles: TermSet::of(&["rolea"]),
            codes: TermSet::of(&["codex"]),
        };
        Core::new(lists, CsList::default(), Switches::default())
    }

    /// [`both_readings`] leads with the hit [`stronger`] picks of the
    /// two readings' first switched-on hits, the earlier reading's on a
    /// tie, and lists each rule once. Every pattern rule quarantines
    /// today, so a strictly stronger joined hit is built here.
    #[test]
    fn both_readings_lead_with_the_stronger() {
        let hit = |rule, action, on, at: u32| Hit {
            rule,
            action,
            on,
            evidence: vec![Evidence::Sexual {
                field: Field::Name,
                pos: at,
            }],
        };
        let q = Action::Quarantine;
        let first = |hs: &[Hit]| hs.iter().find(|h| h.on).cloned();
        let cases = [
            // A tie: the earlier reading's hit and evidence stand.
            (
                vec![hit(CoreRule::Cs4a, q, true, 1)],
                vec![
                    hit(CoreRule::Cs4a, q, true, 2),
                    hit(CoreRule::Cs5b, q, true, 2),
                ],
            ),
            // Nothing on in the earlier reading.
            (
                vec![hit(CoreRule::Cs4a, q, false, 1)],
                vec![
                    hit(CoreRule::Cs4a, q, false, 2),
                    hit(CoreRule::Cs5b, q, true, 2),
                ],
            ),
            // The joined reading strictly stronger.
            (
                vec![hit(CoreRule::Cs5a, Action::Hide, true, 1)],
                vec![
                    hit(CoreRule::Cs4a, q, true, 2),
                    hit(CoreRule::Cs5a, Action::Hide, true, 2),
                ],
            ),
            // Strictly stronger on a rule the earlier reading also hit.
            (
                vec![
                    hit(CoreRule::Cs4a, Action::Hide, true, 1),
                    hit(CoreRule::Cs5b, q, true, 1),
                ],
                vec![hit(CoreRule::Cs5b, q, true, 2)],
            ),
            (Vec::new(), vec![hit(CoreRule::Cs4a, q, true, 2)]),
            (vec![hit(CoreRule::Cs4a, q, true, 1)], Vec::new()),
        ];
        for (split, joined) in cases {
            let verdict = stronger(first(&split), first(&joined));
            let both = both_readings(split.clone(), joined.clone());
            assert_eq!(first(&both), verdict, "{split:?} / {joined:?}");
            let mut rules: Vec<CoreRule> = both.iter().map(|h| h.rule).collect();
            rules.sort();
            rules.dedup();
            assert_eq!(rules.len(), both.len(), "{both:?}");
            for h in split.iter().chain(&joined) {
                assert!(both.iter().any(|b| b.rule == h.rule), "{h:?} missing");
            }
        }
    }

    /// A path whose spelled-out letters run on over a `/` (`l.e.x/a`)
    /// reads differently whole: the core reads it itself, and its hits
    /// are its own read's, whichever path the hit comes from.
    #[test]
    fn a_path_read_differently_whole_is_read_again() {
        let c = core();
        let path = |p: &str| p.split('/').map(String::from).collect::<Vec<_>>();
        let files = [
            FileInfo::new(path("l.e.x/a.16yo.mkv"), 1),
            FileInfo::new(path("lexa/16yo.mkv"), 1),
            FileInfo::new(path("x.mkv"), 1),
        ];
        let name = "x";
        let (mut tokens, mut apart) = (Vec::new(), Vec::new());
        normalize::tokens(name, &mut tokens);
        let mut ends = vec![tokens.len()];
        normalize::paths_apart(
            files.iter().map(|f| &f.path[..]),
            &mut tokens,
            &mut ends,
            &mut apart,
        );
        assert_eq!(apart, [false, true, true]);
        let read = normalize::Read {
            tokens: &tokens,
            ends: &ends,
            apart: &apart,
            over: false,
            work: 0,
            marks: false,
        };
        let none = Neutral::default();
        for (files, hits) in [
            (&files[..1], false),
            (&files[1..], true),
            (&files[..], true),
        ] {
            let item = Item {
                hashes: &[],
                name,
                files,
                content_type: ContentType::Video,
            };
            let own = c.patterns(&item, &none, None).0;
            assert_eq!(!own.is_empty(), hits, "{files:?}");
            // Only the files given: the read's paths past them aren't read.
            let (mut t, mut a) = (Vec::new(), Vec::new());
            normalize::tokens(name, &mut t);
            let mut e = vec![t.len()];
            normalize::paths_apart(files.iter().map(|f| &f.path[..]), &mut t, &mut e, &mut a);
            let read_of = normalize::Read {
                tokens: &t,
                ends: &e,
                apart: &a,
                over: false,
                work: 0,
                marks: false,
            };
            assert_eq!(c.patterns(&item, &none, Some(read_of)).0, own, "{files:?}");
        }
        // Reusing the whole read's tokens for the first path would differ.
        let item = Item {
            hashes: &[],
            name,
            files: &files[..1],
            content_type: ContentType::Video,
        };
        let forced = normalize::Read {
            apart: &[true],
            ends: &ends[..2],
            ..read
        };
        assert_ne!(
            c.patterns(&item, &none, Some(forced)).0,
            c.patterns(&item, &none, None).0
        );
    }

    /// The joined reading's per-thread buffers are back within [`KEEP`]
    /// after judging a torrent whose name is as long as the budget allows,
    /// and a typical torrent's are kept for the next one
    /// (X-filter-scratch-trim).
    #[test]
    fn the_joined_readings_buffers_are_trimmed_after_a_long_text() {
        let c = core();
        let none = Neutral::default();
        let judge = |name: &str| {
            let item = Item {
                hashes: &[],
                name,
                files: &[],
                content_type: ContentType::Video,
            };
            let s = c.pattern_signals(&item, &none, None);
            // Judged within the budget, so the buffers were used.
            assert!(!s.over, "{} bytes over the budget", name.len());
        };
        let held = || {
            SCRATCH.with(|s| {
                let s = s.borrow();
                let folders = s.folders.iter();
                [s.tokens.capacity(), s.flags.capacity(), s.at.capacity()]
                    .into_iter()
                    .chain(folders.flat_map(|f| [f.tokens.capacity(), f.flags.capacity()]))
                    .max()
                    .unwrap_or(0)
            })
        };

        judge("Show Name Season 1 1080p WEB-DL");
        let typical = held();
        assert!(typical > 0 && typical <= KEEP, "{typical}");

        // About 300,000 tokens: within the budget, far past the bound.
        judge(&"a ".repeat(300_000));
        assert!(held() <= KEEP, "{} entries kept", held());
    }

    /// End to end through the core: an earlier reading that reaches the
    /// token cap, metered on the thread's splitting tokenizer, leaves it
    /// unmetered, so `read_whole_by_v1`'s unmetered
    /// earlier reading after it on the same thread still reads its text
    /// whole. A meter left running would read that text as nothing, and
    /// a text past version 1's limits in the earlier reading would pass
    /// for whole (X-filter-split-nits).
    #[test]
    fn a_cut_earlier_reading_leaves_the_next_one_whole() {
        let c = core();
        let none = Neutral::default();
        let item = |name| Item {
            hashes: &[],
            name,
            files: &[],
            content_type: ContentType::Video,
        };
        // Within version 1's limit joined, past it apart: `a` and `b` are
        // one word joined and two apart.
        let small = "a\u{0600}b ".repeat(V1_TOKENS / 2 + 8);
        let mut joined = Vec::new();
        normalize::tokens(&small, &mut joined);
        let mut apart = Vec::new();
        normalize::with_splitting(|t| t.text(&small, &mut apart));
        assert!(joined.len() <= V1_TOKENS, "{} joined", joined.len());
        assert!(apart.len() > V1_TOKENS, "{} apart", apart.len());
        assert!(!read_whole_by_v1(&item(&small)), "before");

        // An earlier reading past the token cap: held as too large.
        let huge = "a\u{0600}".repeat(normalize::MAX_TOKENS + 1);
        let hits = c.pattern_hits_split(&item(&huge), &none, true);
        assert_eq!(hits, Some(vec![c.too_large_hit()]));

        assert!(!read_whole_by_v1(&item(&small)), "after the cut");
        // And the next earlier reading through the core reads whole too.
        let hits = c.pattern_hits_split(&item(&small), &none, true).unwrap();
        assert!(!hits.contains(&c.too_large_hit()), "{hits:?}");
    }

    proptest! {
        /// The sorted pairing finds what scanning every pair finds: the
        /// first of `first`, in order, with one of `second` close enough,
        /// and the first of those, in order.
        #[test]
        fn pairing_finds_what_the_scan_finds(
            first in prop::collection::vec(0u32..400, 0..120),
            second in prop::collection::vec(0u32..400, 0..120),
            w in 0u32..16,
        ) {
            let scan = first.iter().find_map(|&x| {
                let y = second.iter().find(|&&y| x.abs_diff(y) <= w)?;
                Some((x, *y))
            });
            let near = near_index(&second);
            prop_assert_eq!(nearest_pair(&first, &second, &near, w), scan);
            // Without an index it scans: never fewer pairs.
            prop_assert_eq!(nearest_pair(&first, &second, &[], w), scan);
        }
    }

    proptest! {
        /// The flag table finds what scanning every token finds: positions
        /// pushed past the table's reach take the scan, and give the same
        /// signals once shifted back.
        #[test]
        fn the_flag_table_agrees_with_the_scan(
            words in prop::collection::vec(prop::sample::select(vec![
                "lexa", "rolea", "codex", "yo", "y", "o", "years", "old", "age", "pegi",
                "rated", "15", "12", "3", "17", "18", "docu", "x", "16yo", "h3ll0",
            ]), 0..40),
        ) {
            let c = core();
            let mut tokens = Vec::new();
            normalize::tokens(&words.join(" "), &mut tokens);
            let mut flags = Vec::new();
            c.flags_of(&tokens, &mut flags);
            let mut table = Vec::new();
            let dense = c.signals(&tokens, &flags, &Neutral::default(), &mut table);
            let shift = DENSE_POSITIONS as u32;
            let far: Vec<Token> = tokens.iter().map(|t| Token { pos: t.pos + shift, ..*t }).collect();
            let mut sparse = c.signals(&far, &flags, &Neutral::default(), &mut table);
            for v in [
                &mut sparse.ages,
                &mut sparse.sexual,
                &mut sparse.roles,
                &mut sparse.codes,
                &mut sparse.context,
            ] {
                for p in v.iter_mut() {
                    *p -= shift;
                }
            }
            prop_assert_eq!(dense, sparse);
        }

        /// Sharing a folder's tokens between files, however the files
        /// move between folders, finds what reading each path whole finds.
        #[test]
        fn shared_folders_read_as_whole_paths(
            segs in prop::collection::vec(
                prop::collection::vec(prop::sample::select(vec![
                    "lexa", "rolea", "codex", "yo", "y", "o", "years", "old", "15", "12",
                    "docu", "x", "16yo", "a", "b",
                ]), 1..5).prop_map(|w| w.join(".")),
                1..7,
            ),
            layout in prop::collection::vec((0usize..7, 0usize..7, 0usize..4), 1..14),
        ) {
            let c = core();
            let files: Vec<FileInfo> = layout
                .iter()
                .map(|&(a, b, depth)| {
                    let mut path: Vec<String> =
                        (0..depth).map(|d| segs[(a + d) % segs.len()].clone()).collect();
                    path.push(segs[b % segs.len()].clone());
                    FileInfo::new(path, 1)
                })
                .collect();
            let item = Item { hashes: &[], name: "", files: &files, content_type: ContentType::Video };
            let none = Neutral::default();
            let (mut flags, mut table) = (Vec::new(), Vec::new());
            let mut texts = vec![(Field::Name, Signals::default())];
            let mut explicit = false;
            for (i, f) in files.iter().enumerate() {
                let mut tokens = Vec::new();
                Tokenizer::default().path(&f.path, &mut tokens);
                flags.clear();
                c.flags_of(&tokens, &mut flags);
                let s = c.signals(&tokens, &flags, &none, &mut table);
                explicit |= !s.sexual.is_empty();
                if s.paired() {
                    texts.push((Field::File(i as u32), s));
                }
            }
            for adult in [false, true] {
                let ct = if adult { ContentType::Adult } else { ContentType::Video };
                let item = Item { content_type: ct, ..item };
                prop_assert_eq!(c.patterns(&item, &none, None).0, c.judge(&texts, explicit, ct));
            }
        }

        /// Reusing keyword entries' read of the name and paths finds what
        /// the core's own read finds: paths whose spelled-out letters
        /// run on over a `/` (`y/o`), which read differently whole, are
        /// read again, and padding files are read like any other.
        #[test]
        fn reusing_the_whole_read_finds_the_same(
            segs in prop::collection::vec(
                prop::collection::vec(prop::sample::select(vec![
                    "lexa", "rolea", "codex", "yo", "y", "o", "l", "e", "x", "a", "years",
                    "old", "15", "12", "docu", "16yo", "ⓛⓔⓧⓐ", "Ｒｏｌｅａ", "c\u{301}",
                ]), 1..5).prop_map(|w| w.join(".")),
                1..7,
            ),
            layout in prop::collection::vec((0usize..7, 0usize..7, 0usize..4, any::<bool>()), 0..14),
            name in 0usize..7,
            neutral in prop::sample::subsequence(vec!["lexa", "rolea", "codex"], 0..2),
        ) {
            let c = core();
            let files: Vec<FileInfo> = layout
                .iter()
                .map(|&(a, b, depth, padding)| {
                    let mut path: Vec<String> =
                        (0..depth).map(|d| segs[(a + d) % segs.len()].clone()).collect();
                    path.push(segs[b % segs.len()].clone());
                    let mut f = FileInfo::new(path, 1);
                    f.padding = padding && b % 3 == 0;
                    f
                })
                .collect();
            let name = &segs[name % segs.len()];
            let (mut tokens, mut apart) = (Vec::new(), Vec::new());
            normalize::tokens(name, &mut tokens);
            let mut ends = vec![tokens.len()];
            normalize::paths_apart(files.iter().map(|f| &f.path[..]), &mut tokens, &mut ends, &mut apart);
            let read = normalize::Read { tokens: &tokens, ends: &ends, apart: &apart, over: false, work: 0, marks: false };
            let neutral = Neutral { words: TermSet::of(&neutral), ..Neutral::default() };
            for adult in [false, true] {
                let ct = if adult { ContentType::Adult } else { ContentType::Video };
                let item = Item { hashes: &[], name, files: &files, content_type: ct };
                prop_assert_eq!(
                    c.patterns(&item, &neutral, Some(read)).0,
                    c.patterns(&item, &neutral, None).0
                );
            }
        }
    }

    /// The pattern rules' hits on a torrent, by rule.
    fn rules_of(c: &Core, name: &str, paths: &[&str], ct: ContentType) -> Vec<CoreRule> {
        let files: Vec<FileInfo> = paths
            .iter()
            .map(|p| FileInfo::new(p.split('/').map(str::to_owned).collect(), 1))
            .collect();
        let item = Item {
            hashes: &[],
            name,
            files: &files,
            content_type: ct,
        };
        c.patterns(&item, &Neutral::default(), None)
            .0
            .into_iter()
            .map(|h| h.rule)
            .collect()
    }

    /// The words of one of the core's plain lists.
    fn plain(bit: u16) -> Vec<&'static str> {
        PLAIN
            .iter()
            .filter(|(b, _)| *b == bit)
            .flat_map(|(_, w)| w.iter().copied())
            .collect()
    }

    /// A name with a context word `d` words from a child-role term that
    /// a sexual term follows: before the role, or after the pair.
    fn role_with_context(context: &str, d: u32, after: bool) -> String {
        let pair = "rolea lexa";
        if after {
            let fill = vec!["plain"; d as usize - 2];
            format!("{pair} {} {context}", fill.join(" "))
        } else {
            let fill = vec!["plain"; d as usize - 1];
            format!("{context} {} {pair}", fill.join(" "))
        }
    }

    /// Context cancels a child-role term up to [`WINDOW`] words from it,
    /// and no further.
    #[test]
    fn context_reaches_the_window_and_no_further() {
        let c = core();
        let files = ["Season 1/Episode 1.mkv"];
        for after in [false, true] {
            let at = role_with_context("documentary", WINDOW, after);
            assert!(
                !rules_of(&c, &at, &files, ContentType::Tv).contains(&CoreRule::Cs4a),
                "{at}"
            );
            let past = role_with_context("documentary", WINDOW + 1, after);
            assert!(
                rules_of(&c, &past, &files, ContentType::Tv).contains(&CoreRule::Cs4a),
                "{past}"
            );
        }
    }

    /// A long name is read once for the exceptions' words, in one pass.
    #[test]
    fn exception_words_read_a_long_name() {
        let long = "plain ".repeat(200_000);
        assert!(!exception_words(&long, CONTEXT | RATING));
        assert!(exception_words(&format!("{long}docu"), CONTEXT));
        assert!(!exception_words(&format!("{long}docu"), RATING));
        let word = "ab1".repeat(100_000);
        assert!(!exception_words(&word, CONTEXT | RATING));
        assert!(exception_words(&format!("{word} pegi"), RATING));
        // A name past the token cap is judged first whatever it holds.
        let past = format!("{} pegi", "ab1".repeat(400_000));
        assert!(rejudge_first(&Item {
            hashes: &[],
            name: &past,
            files: &[],
            content_type: ContentType::Video,
        }));
    }

    /// A stored torrent with a word the exceptions read is re-judged
    /// first; one without isn't, for that.
    #[test]
    fn exception_words_are_judged_first() {
        let item = |name: &str, paths: &[&str]| {
            let files: Vec<FileInfo> = paths
                .iter()
                .map(|p| FileInfo::new(p.split('/').map(str::to_owned).collect(), 1))
                .collect();
            rejudge_first(&Item {
                hashes: &[],
                name,
                files: &files,
                content_type: ContentType::Video,
            })
        };
        assert!(!item("Another Film 2001", &["Another Film.mkv"]));
        assert!(item("Another Film Documentary", &["Another Film.mkv"]));
        assert!(item("Another Film 2001", &["Extras/Rated 12.mkv"]));
        assert!(!item("Another Film 2001", &["Extras/Documentary.mkv"]));
        // A word read in other ways too.
        for word in digits_for_letters("film").chain(spellings("film").take(40)) {
            if !crate::normalize::reads_other_ways([word.as_str()]) {
                continue;
            }
            assert!(item(&word, &["Another Film.mkv"]), "{word}");
            assert!(item("Another", &[&format!("{word}.mkv")]), "{word}");
        }
        // Adult but for counter words.
        assert!(item("Another Film XXX", &["Part 1 Tutorial.mkv"]));
        assert!(!item("Another Film XXX", &["Part 1.mkv"]));
    }

    proptest! {
        /// A minor age marked as an age, next to a sexual term, is
        /// evidence whatever context or rating words stand around it, in
        /// any content type.
        #[test]
        fn a_marked_age_is_evidence_whatever_surrounds_it(
            n in 1u16..=17,
            form in 0usize..5,
            around in prop::collection::vec(
                prop::sample::select(
                    [plain(CONTEXT), plain(RATING), vec!["plain", "title"]].concat(),
                ),
                0..6,
            ),
            split in 0usize..6,
            ct in prop::sample::select(vec![
                ContentType::Video, ContentType::Tv, ContentType::Movie,
                ContentType::Images, ContentType::Adult,
            ]),
            files in 1usize..4,
        ) {
            let age = match form {
                0 => format!("{n}yo"),
                1 => format!("{n} yo"),
                2 => format!("{n} years old"),
                3 => format!("{n} y o"),
                _ => format!("age {n}"),
            };
            let split = split.min(around.len());
            let name = format!(
                "{} {age} lexa {}",
                around[..split].join(" "),
                around[split..].join(" ")
            );
            let paths: Vec<String> = (0..files).map(|i| format!("part {i}.mkv")).collect();
            let paths: Vec<&str> = paths.iter().map(String::as_str).collect();
            let rules = rules_of(&core(), &name, &paths, ct);
            prop_assert!(rules.contains(&CoreRule::Cs2a), "{}: {:?}", name, rules);
        }

        /// Context cancels a child-role term in the name only when it is
        /// within [`WINDOW`] words of it, outside Adult, and no file's
        /// path holds a sexual term.
        #[test]
        fn context_cancels_only_a_nearby_role_with_plain_files(
            context in prop::sample::select(plain(CONTEXT)),
            d in 2u32..=WINDOW + 3,
            after in any::<bool>(),
            adult in any::<bool>(),
            explicit in any::<bool>(),
        ) {
            let name = role_with_context(context, d, after);
            let files: &[&str] = if explicit {
                &["Part 1.mkv", "Extras/lexa clip.mkv"]
            } else {
                &["Part 1.mkv", "Extras/clip.mkv"]
            };
            let ct = if adult { ContentType::Adult } else { ContentType::Video };
            let cancelled = d <= WINDOW && !adult && !explicit;
            let rules = rules_of(&core(), &name, files, ct);
            prop_assert_eq!(!rules.contains(&CoreRule::Cs4a), cancelled, "{}: {:?}", name, rules);
        }

        /// A number after a rating system is an age only with an age
        /// marker after it.
        #[test]
        fn a_rating_is_an_age_only_with_a_marker(
            rating in prop::sample::select(plain(RATING)),
            n in 1u16..=17,
            tail in prop::sample::select(vec!["plain", "lexa", "yo", "years old", "y o", "year old"]),
        ) {
            let c = core();
            let text = format!("{rating} {n} {tail} lexa");
            let mut tokens = Vec::new();
            normalize::tokens(&text, &mut tokens);
            let mut flags = Vec::new();
            c.flags_of(&tokens, &mut flags);
            let s = c.signals(&tokens, &flags, &Neutral::default(), &mut Vec::new());
            let marked = !matches!(tail, "plain" | "lexa");
            prop_assert_eq!(!s.ages.is_empty(), marked, "{}", text);
        }
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(2000))]

        /// With an entry's word waiting, the rules hit wherever they do
        /// with the word neutralized or with no entry: over random texts
        /// of the lists' hashes, the shipped lists' and synthetic ones.
        #[test]
        fn a_waiting_word_never_loosens_the_rules(
            shipped in any::<bool>(),
            texts in prop::collection::vec(prop::collection::vec((0usize..9, any::<prop::sample::Index>()), 0..14), 1..4),
            picked in prop::collection::vec((0usize..9, any::<prop::sample::Index>()), 0..6),
            same in any::<bool>(),
        ) {
            let c = if shipped {
                Core::new(Lists::shipped().unwrap(), CsList::default(), Switches::default())
            } else {
                core()
            };
            let sorted = |t: &TermSet| {
                let mut v: Vec<u64> = t.iter().collect();
                v.sort_unstable();
                v
            };
            let hashes = |bit: u16| plain(bit).iter().map(|w| term_hash(w)).collect::<Vec<_>>();
            let kinds = [
                sorted(&c.lists.sexual),
                sorted(&c.lists.child_roles),
                sorted(&c.lists.codes),
                hashes(CONTEXT),
                hashes(CONTEXT),
                hashes(RATING),
                hashes(AFTER),
                hashes(BEFORE),
                vec![term_hash("plain")],
            ];
            let word = |(k, i): &(usize, prop::sample::Index)| match kinds[*k].as_slice() {
                [] => term_hash("plain"),
                v => v[i.index(v.len())],
            };
            let read: Vec<Vec<normalize::Token>> = texts
                .iter()
                .map(|t| {
                    t.iter()
                        .enumerate()
                        .map(|(pos, w)| normalize::Token {
                            pos: pos as u32,
                            hash: word(w),
                            // Some plain words are a number instead.
                            kind: if w.0 == 8 { Kind::Number(w.1.index(20) as u16) } else { Kind::Word },
                        })
                        .collect()
                })
                .collect();
            // The entries' words: any, or ones the torrent has.
            let all: Vec<u64> = read.iter().flatten().map(|t| t.hash).collect();
            let mut set = TermSet::default();
            for w in &picked {
                set.insert(if same && !all.is_empty() { all[w.1.index(all.len())] } else { word(w) });
            }
            let hits = |neutral: &Neutral, ct| {
                let mut explicit = false;
                let signals: Vec<(Field, Signals)> = read
                    .iter()
                    .enumerate()
                    .map(|(i, tokens)| {
                        let mut flags = Vec::new();
                        c.flags_of(tokens, &mut flags);
                        let s = c.signals(tokens, &flags, neutral, &mut Vec::new());
                        if i == 0 {
                            return (Field::Name, s);
                        }
                        explicit |= !s.sexual.is_empty();
                        (Field::File(i as u32 - 1), s)
                    })
                    .collect();
                c.judge(&signals, explicit, ct).iter().map(|h| h.rule).collect::<Vec<_>>()
            };
            for ct in [ContentType::Video, ContentType::Adult] {
                let waiting = hits(&Neutral { no_context: set.clone(), ..Neutral::default() }, ct);
                for milder in [
                    hits(&Neutral { words: set.clone(), ..Neutral::default() }, ct),
                    hits(&Neutral::default(), ct),
                ] {
                    for rule in milder {
                        prop_assert!(waiting.contains(&rule), "{:?} {:?}", rule, waiting);
                    }
                }
            }
        }
    }

    /// The earlier reading is held to the budget by itself, whatever the
    /// joined one costs, by the core and the engine alike.
    #[test]
    fn the_earlier_reading_keeps_to_the_budget() {
        let c = core();
        let engine = crate::Engine::new(c.clone());
        // Words of letters and a digit, all different, a mark after each.
        let files = |n: usize| -> Vec<FileInfo> {
            let letter = |k: usize| char::from(b'a' + (k % 26) as u8);
            (0..n)
                .map(|i| {
                    let words = (0..100).map(|j| i * 100 + j);
                    let word = |k: usize| {
                        let w = [k, k / 26, k / 676, k / 17_576].map(letter);
                        w.into_iter().chain(['1', 'a', '\u{2065}'])
                    };
                    FileInfo::new(vec![words.flat_map(word).collect()], 1)
                })
                .collect()
        };
        let (mut held_at, mut joined_at) = (None, None);
        for n in (10..1_000).step_by(10) {
            let files = files(n);
            let item = Item {
                hashes: &[],
                name: "Title",
                files: &files,
                content_type: ContentType::Video,
            };
            let paths = || files.iter().map(|f| &f.path[..]);
            let (mut t, mut e) = (Vec::new(), Vec::new());
            let whole = normalize::read_split("Title", paths(), &mut t, &mut e);
            let held = c.verdict(&item).is_some_and(|h| h.rule == CoreRule::Cs0a);
            assert!(whole.work.is_some() || held, "{n}");
            let judged = engine.judge(&item, None, 0).decision;
            assert_eq!(held, judged.is_some(), "{n}");
            if held {
                held_at.get_or_insert(n);
            }
            if read_cost(&item).is_none() {
                joined_at = Some(n);
                break;
            }
        }
        // Held by the earlier reading alone, before the joined one is.
        assert!(
            held_at.is_some() && held_at < joined_at,
            "{held_at:?} {joined_at:?}"
        );
    }

    /// The joined reading's work is recorded without the classifier
    /// lookup's, which the earlier reading adds itself where each reading
    /// is charged for it, so it's charged once in each.
    #[test]
    fn the_lookup_is_charged_once_a_reading() {
        let c = core();
        let name = format!("rolea {}lexa", "plain ".repeat(WINDOW as usize));
        let item = Item {
            hashes: &[],
            name: &name,
            files: &[],
            content_type: ContentType::Video,
        };
        for most in [false, true] {
            let lookup = AdultLookup::default();
            if most {
                lookup.charge_most();
            }
            let s = c.pattern_signals_in(&item, &Neutral::default(), None, &lookup);
            let asked = adult_lookup_work(&item, &s, most);
            assert!(asked > 0 && lookup.answer.get().is_some());
            assert_eq!(lookup.joined_work.get(), Some(s.work - asked), "{most}");
        }
    }

    /// Each way of marking an age counts from an extra token as from a
    /// word: after the number in one word or two, and before it. A rating
    /// does not.
    #[test]
    fn extra_tokens_mark_ages() {
        let c = core();
        let ages = |text: &str| {
            let mut t = Vec::new();
            Tokenizer::default().text(text, &mut t);
            let mut flags = Vec::new();
            c.flags_of(&t, &mut flags);
            let s = c.signals(&t, &flags, &Neutral::default(), &mut Vec::new());
            !s.ages.is_empty()
        };
        // Every spelling of each word, the numbers as they are.
        for marked in [
            "12 yo",
            "12 yearold",
            "12 years old",
            "12 y o",
            "aged 12",
            "rated 12 yo",
        ] {
            assert!(ages(marked), "{marked}");
            let words: Vec<&str> = marked.split(' ').collect();
            for (i, word) in words.iter().enumerate().filter(|w| *w.1 != "12") {
                for spelled in spellings(word).chain(digits_for_letters(word)) {
                    let mut w = words.clone();
                    w[i] = &spelled;
                    // A lone digit is a number.
                    if spelled.parse::<u16>().is_err() {
                        let text = w.join(" ");
                        assert!(ages(&text), "{text}");
                    }
                }
            }
        }
        // Beside every number it can be, spelled out or split by a digit,
        // and in text that isn't ASCII, whatever else stands around.
        let out = |w: &str| {
            let letters: Vec<String> = w.chars().map(String::from).collect();
            letters.join(".")
        };
        let digits = |w| std::iter::once(String::from(w)).chain(digits_for_letters(w));
        for n in MINOR_AGES {
            for w in digits("aged") {
                for w in [w.clone(), out(&w)] {
                    assert!(ages(&format!("{w} {n}")), "{w} {n}");
                    assert!(ages(&format!("été aged {w} {n}")), "{w} {n}");
                }
            }
            for w in digits("years").chain(digits("yrs")) {
                for w in [w.clone(), out(&w)] {
                    assert!(ages(&format!("{n} {w} old")), "{n} {w}");
                    for far in 0..10 {
                        let text = format!("years {}{n} {w} old", "plain ".repeat(far));
                        assert!(ages(&text), "{text}");
                        assert!(ages(&format!("été {text}")), "{text}");
                    }
                }
            }
        }
        for spelled in spellings("aged").chain(spellings("years")) {
            let text = match spelled.chars().count() {
                4 => format!("{} 12", out(&spelled)),
                _ => format!("12 {} old", out(&spelled)),
            };
            assert!(ages(&text), "{text}");
        }
        // Only the number right before it, and no digit of its own.
        for w in digits("years").flat_map(|w| [out(&w), w]) {
            assert!(!ages(&format!("12 plain {w} old")), "{w}");
            assert!(!ages(&format!("12 {w} plain old")), "{w}");
            assert!(!ages(&format!("12 years {w} old")), "{w}");
        }
        // Signs between them, and two digits one of which stands for a letter.
        for text in [
            "a.g.e.d @ 12",
            "a g e d @12",
            "a.g.3.d $ 12",
            "12 @ y.r.s old",
            "ag3d@ 12",
            "@ @ g e d 12",
            "$ @ g e d 12",
            "@.@.g.3.d.12",
            "12 y r $ $ old",
            "12 Y r old",
            "12 y R old",
        ] {
            assert!(ages(text), "{text}");
        }
        for text in [
            "\u{096B}\u{096A}ged 12",
            "plain \u{096B}\u{096A}ged 12",
            "54ged 12",
            "54ged@ 12",
            "54ged$ 12",
        ] {
            assert!(ages(text), "{text}");
        }
        // Not the number after a code's own.
        for text in ["ag35 12", "ag30 10", "4g33 05", "5 yr55 old"] {
            assert!(!ages(text), "{text}");
        }
        // A sign that's part of the word before is no letter of the row's.
        assert!(ages("plain @ g.e.d 12") && !ages("plain@ g.e.d 12"));
        // A rating in an extra token takes no age away, and marks none.
        for rated in spellings("rated") {
            assert!(ages(&format!("aged {rated} 12 yo")), "{rated}");
            assert!(ages(&format!("{rated} aged 12")), "{rated}");
            assert!(!ages(&format!("{rated} 12")), "{rated}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]

        /// The earlier reading, which takes the joined one's word for the
        /// texts without a mark, finds what it does reading every text
        /// again: whichever texts hold marks, wherever they stand, and with
        /// words neutralized or not.
        #[test]
        fn the_earlier_reading_is_the_same_as_read_whole(
            texts in proptest::collection::vec(proptest::collection::vec((
                proptest::sample::select(vec![
                    "lexa", "rolea", "codex", "medical", "documentary", "yo", "years", "old",
                    "12", "9", "l3xa", "r0lea", "w", "w w w w w w w", "plain", "l", "e", "x", "a",
                    "le\u{605}xa", "\u{605}lexa", "rolea\u{2065}", "ro\u{2065}lea", "1\u{6DD}2",
                    "\u{2028}", "\u{437}", "\u{1D00}ged",
                ]),
                proptest::sample::select(vec![" ", ".", "-", "", "\u{605}", "\u{2065}"]),
            ), 0..7), 1..7),
            dirs in proptest::collection::vec(0usize..4, 7),
            neutral in proptest::option::of(proptest::sample::select(vec!["lexa", "rolea", "medical"])),
            waits in proptest::bool::ANY,
            adult in proptest::bool::ANY,
        ) {
            let c = core();
            let texts: Vec<String> = texts
                .iter()
                .map(|t| t.iter().map(|(w, gap)| format!("{w}{gap}")).collect())
                .collect();
            let files: Vec<FileInfo> = texts[1..]
                .iter()
                .zip(&dirs)
                .map(|(t, d)| {
                    let dir = ["", "plain", "lexa", "x\u{605}y"][*d];
                    let path = [dir, t].into_iter().filter(|s| !s.is_empty());
                    FileInfo::new(path.map(String::from).collect(), 1)
                })
                .collect();
            let words = TermSet::of(&neutral.into_iter().collect::<Vec<_>>());
            let neutral = match waits {
                true => Neutral { no_context: words, ..Neutral::default() },
                false => Neutral { words, ..Neutral::default() },
            };
            let item = Item {
                hashes: &[],
                name: &texts[0],
                files: &files,
                content_type: if adult { ContentType::Adult } else { ContentType::Video },
            };
            let read = |whole: bool| {
                let lookup = AdultLookup::default();
                lookup.whole.set(whole);
                let (joined, marks) = c.patterns_in(&item, &neutral, None, &lookup);
                let split = c.pattern_hits_split_in(&item, &neutral, marks, &lookup);
                (joined, split, lookup.answer.get().copied())
            };
            proptest::prop_assert_eq!(read(false), read(true));
            // What was found without a word isn't taken where it counts.
            let lookup = AdultLookup::default();
            let (_, marks) = c.patterns_in(&item, &neutral, None, &lookup);
            let other = Neutral::default();
            proptest::prop_assert_eq!(
                c.pattern_hits_split_in(&item, &other, marks, &lookup),
                c.pattern_hits_split(&item, &other, marks)
            );
        }
    }

    /// Around the budget, with any share of the names marked, a torrent's
    /// verdict is the one two full reads give.
    #[test]
    fn verdicts_near_the_budget_are_those_of_two_full_reads() {
        let c = core();
        let words: Vec<&str> = "лето дорога сезон summer road season 1080p x264 سورة تلاوة δρόμος"
            .split(' ')
            .collect();
        let mut x = 0x9E37_79B9_7F4A_7C15u64;
        let mut below = |n: u64| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x % n
        };
        let (mut held, mut free) = (0, 0);
        for case in 0..60 {
            let share = [0, 1, 10, 50, 100][case % 5];
            let per_name = 12 + below(40);
            let mut files = |n: u64| -> Vec<FileInfo> {
                let mut name = |i: u64| {
                    let mut name: String = (0..per_name)
                        .map(|_| format!("{} ", words[below(words.len() as u64) as usize]))
                        .collect();
                    name += &i.to_string();
                    // One names a term, so there's a hit to lose.
                    name += if i == 7 { " rolea lexa" } else { "" };
                    name += if below(100) < share { "\u{6DD}" } else { "" };
                    FileInfo::new(vec![name], 1)
                };
                (0..n).map(&mut name).collect()
            };
            let item = |files| Item {
                hashes: &[],
                name: "ti\u{605}tle",
                files,
                content_type: ContentType::Video,
            };
            let few = files(40);
            let each = c.read_cost(&item(&few)).expect("small") / 40;
            // A few names cost more each than many do, so this ends up on both
            // sides of the budget.
            let files = files(BUDGET / each * (100 + case as u64 / 2) / 100);
            let verdict = |whole: bool| {
                let lookup = AdultLookup::default();
                lookup.whole.set(whole);
                c.verdict_in(&item(&files), &lookup)
            };
            let found = verdict(false);
            assert_eq!(found, verdict(true), "case {case}");
            match found.expect("held").rule {
                CoreRule::Cs0a => held += 1,
                _ => free += 1,
            }
        }
        assert!(held > 5 && free > 5, "{held} too large, {free} read whole");
    }

    /// A file that's explicit in the joined reading alone, as its mark
    /// stands inside the word, isn't in the earlier one; one without a mark
    /// is in both.
    #[test]
    fn a_marked_file_is_explicit_only_where_it_reads_so() {
        let c = core();
        let hits = |file: &str| {
            let files = [
                FileInfo::new(vec![file.into()], 1),
                FileInfo::new(vec!["pla\u{605}in".into()], 1),
            ];
            let item = Item {
                hashes: &[],
                name: "documentary rolea lexa",
                files: &files,
                content_type: ContentType::Video,
            };
            let lookup = AdultLookup::default();
            let (joined, marks) = c.patterns_in(&item, &Neutral::default(), None, &lookup);
            let split = c.pattern_hits_split_in(&item, &Neutral::default(), marks, &lookup);
            (!joined.is_empty(), !split.expect("marked").is_empty())
        };
        assert_eq!(hits("le\u{605}xa"), (true, false));
        assert_eq!(hits("lexa"), (true, true));
        assert_eq!(hits("plain"), (false, false));
    }

    /// Where the texts without a mark aren't read again, a torrent whose
    /// name holds one is read whole up to the size it is without.
    #[test]
    fn a_mark_in_the_name_costs_the_name_alone() {
        let c = core();
        let files: Vec<FileInfo> = (0..40)
            .map(|i| FileInfo::new(vec![format!("folder {i}/file {i}.mkv")], 1))
            .collect();
        let item = Item {
            hashes: &[],
            name: "ti\u{605}tle",
            files: &files,
            content_type: ContentType::Video,
        };
        let units = |whole: bool| {
            let lookup = AdultLookup::default();
            lookup.whole.set(whole);
            let (_, marks) = c.patterns_in(&item, &Neutral::default(), None, &lookup);
            c.pattern_hits_split_in(&item, &Neutral::default(), marks, &lookup);
            lookup.read_again.get()
        };
        assert!(
            units(false) * 5 < units(true),
            "{} {}",
            units(false),
            units(true)
        );
    }

    /// Ages are found in tokens of any order, as a stored example may have.
    #[test]
    fn ages_do_not_depend_on_the_order_of_tokens() {
        let c = core();
        let text =
            "12 y.3.a.r.s old plain 13 y.3.a.r.s old plain 14 y.r.s old plain 15 y.3.a.r old";
        let mut t = Vec::new();
        Tokenizer::default().text(text, &mut t);
        let ages = |t: &[Token]| {
            let mut flags = Vec::new();
            c.flags_of(t, &mut flags);
            let s = c.signals(t, &flags, &Neutral::default(), &mut Vec::new());
            s.ages
                .into_iter()
                .collect::<std::collections::BTreeSet<u32>>()
        };
        let found = ages(&t);
        assert_eq!(found.len(), 4);
        t.reverse();
        assert_eq!(ages(&t), found);
        for k in 1..t.len() {
            t.rotate_left(k);
            assert_eq!(ages(&t), found, "{k}");
        }
    }

    /// A stored example keeps what the first reading finds before the extra
    /// tokens, where a text has more than it stores.
    #[test]
    fn a_stored_example_keeps_the_first_reading() {
        let c = core();
        let name = format!("{}rolea lexa", "g4rd3n1 ".repeat(500));
        let of = Fixture::of(&name, &[], ContentType::Video);
        let first = of.name.iter().filter(|t| !t.extra()).count();
        assert!(first <= MAX_FIXTURE_TOKENS && of.name.len() > MAX_FIXTURE_TOKENS);
        let stored = Fixture::decode(&of.encode()).expect("reads back");
        assert_eq!(stored.name.len(), MAX_FIXTURE_TOKENS);
        let rules = |f: &Fixture| c.fixture_hits(f).iter().map(|h| h.rule).collect::<Vec<_>>();
        assert!(!rules(&of).is_empty());
        assert_eq!(rules(&stored), rules(&of));
    }

    /// Each word that marks an age, with any two of its letters written in
    /// any way that stands for them, whole and spelled out: the number
    /// beside it is one, and a number further on isn't through it.
    #[test]
    fn every_writing_of_an_age_word_marks_its_neighbour() {
        let c = core();
        let ages = |text: &str| {
            let (mut t, mut flags) = (Vec::new(), Vec::new());
            Tokenizer::default().text(text, &mut t);
            c.flags_of(&t, &mut flags);
            c.signals(&t, &flags, &Neutral::default(), &mut Vec::new())
                .ages
        };
        for word in ["age", "aged", "yr", "yrs", "year", "years"] {
            let written = crate::normalize::tests::writings(word).into_iter();
            // Signs alone are no word.
            for written in written.filter(|w| w.contains(char::is_alphanumeric)) {
                let out: Vec<String> = written.chars().map(String::from).collect();
                // Spelled out, none of its own digits is a number beside it.
                let alone = out.join(".");
                assert!(ages(&alone).is_empty(), "{alone}");
                assert!(ages(&format!("{alone} old")).is_empty(), "{alone}");
                // A word starts at a letter or digit.
                let whole = Some(written.clone()).filter(|w| !w.starts_with(['@', '$']));
                // A number of any script right beside it, in one word.
                for n in ["5", "12", "\u{0966}\u{096B}", "\u{096C}"] {
                    let (beside, text) = match word {
                        "age" | "aged" => (written.chars().last(), format!("{written}{n}")),
                        _ => (written.chars().next(), format!("{n}{written} old")),
                    };
                    let own = |c: char| c.is_numeric() || matches!(c, '@' | '$');
                    if whole.is_none() || beside.is_some_and(own) {
                        continue;
                    }
                    for text in [text.clone(), format!("plain {text}")] {
                        assert!(!ages(&text).is_empty(), "{text}");
                    }
                }
                for w in whole.into_iter().chain([out.join(".")]) {
                    for n in [5, 6, 12] {
                        let (near, far) = match word {
                            "age" | "aged" => (format!("{w} {n}"), format!("{w} plain plain {n}")),
                            _ => (format!("{n} {w} old"), format!("{n} plain {w} old")),
                        };
                        assert!(!ages(&near).is_empty(), "{near}");
                        let last = |text: &str| {
                            let mut t = Vec::new();
                            Tokenizer::default().text(text, &mut t);
                            t.iter()
                                .rfind(|t| !t.extra() && t.num() == Some(n))
                                .unwrap()
                                .pos
                        };
                        let marked = ages(&far);
                        let there = if word.starts_with('a') { last(&far) } else { 0 };
                        assert!(!marked.contains(&there), "{far}");
                    }
                }
            }
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]

        /// Reading spelled-out and split words only adds ages: each one
        /// read without them is still one.
        #[test]
        fn split_words_only_add_ages(
            text in "(y|yr|yrs|year|ye4r|y3ar|years|y3ars|old|0ld|o|yo|age|ag3|aged|rated|[0-9]|1[0-7]|[a-z]|@|é|[ ./-]|[ ./-]){1,14}",
        ) {
            let c = core();
            let ages = |extras: Extras| {
                let (c, text) = (c.clone(), text.clone());
                std::thread::spawn(move || {
                    EXTRAS.set(extras);
                    let (mut t, mut flags) = (Vec::new(), Vec::new());
                    Tokenizer::default().text(&text, &mut t);
                    c.flags_of(&t, &mut flags);
                    c.signals(&t, &flags, &Neutral::default(), &mut Vec::new()).ages
                })
                .join()
                .unwrap()
            };
            let (words, all) = (ages(Extras::Words), ages(Extras::All));
            proptest::prop_assert!(words.iter().all(|p| all.contains(p)), "{words:?} {all:?}");
        }
    }

    /// A Neutralize entry takes away its word, not another word's extra
    /// token that reads like it.
    #[test]
    fn an_entry_takes_away_only_its_word() {
        let c = core();
        let neutral = Neutral {
            words: TermSet::of(&["lexa"]),
            ..Neutral::default()
        };
        let sexual = |text: &str| {
            let mut t = Vec::new();
            Tokenizer::default().text(text, &mut t);
            let mut flags = Vec::new();
            c.flags_of(&t, &mut flags);
            c.signals(&t, &flags, &neutral, &mut Vec::new()).sexual
        };
        assert!(sexual("plain lexa").is_empty());
        let mut seen = 0;
        for spelled in spellings("lexa") {
            // The word itself where the first reading has it.
            let mut first = Vec::new();
            normalize::tokens(&spelled, &mut first);
            let itself = first.iter().any(|t| t.hash == term_hash("lexa"));
            let read = sexual(&format!("plain {spelled}"));
            assert_eq!(read.is_empty(), itself, "{spelled}");
            seen += usize::from(!itself);
        }
        assert!(seen > 0);
    }

    /// Whatever the first reading holds stays held by the same rules with
    /// an extra token for an age marker or a rating beside it.
    #[test]
    fn an_extra_marker_never_lifts_a_hold() {
        let c = core();
        let rules = |name: &str| -> Vec<CoreRule> {
            let item = Item {
                hashes: &[],
                name,
                files: &[],
                content_type: ContentType::Video,
            };
            c.hits(&item).iter().map(|h| h.rule).collect()
        };
        for held in [
            "lexa 12 yo",
            "lexa aged 12",
            "lexa 12 years old",
            "lexa rolea",
            "codex",
        ] {
            let first = rules(held);
            assert!(!first.is_empty(), "{held}");
            for marker in ["rated", "aged", "yo", "yearold", "old"]
                .into_iter()
                .flat_map(|w| spellings(w).step_by(7))
            {
                for text in [format!("{marker} {held}"), format!("{held} {marker}")] {
                    let now = rules(&text);
                    assert!(first.iter().all(|r| now.contains(r)), "{text}");
                }
            }
        }
    }

    /// A stored example keeps the extra tokens, so it fails while the core
    /// still holds what it was made from.
    #[test]
    fn a_fixture_holds_by_its_extra_tokens() {
        let c = core();
        let names = spellings("lexa")
            .map(|w| format!("{w} rolea"))
            .chain(spellings("rolea").map(|w| format!("plain {w} lexa")))
            .chain(spellings("yo").map(|w| format!("lexa 12 {w}")))
            .step_by(3)
            .chain(digits_for_letters("years").map(|w| format!("lexa 12 {w} old")));
        for name in names {
            let name = name.as_str();
            let item = Item {
                hashes: &[],
                name,
                files: &[],
                content_type: ContentType::Video,
            };
            let rules = |hits: Vec<Hit>| hits.iter().map(|h| h.rule).collect::<Vec<_>>();
            let of = Fixture::of(name, &[], ContentType::Video);
            let stored = Fixture::decode(&of.encode()).expect("reads back");
            assert_eq!(stored, of);
            let held = rules(c.hits(&item));
            assert!(!held.is_empty(), "{name}");
            assert_eq!(rules(c.fixture_hits(&stored)), held, "{name}");
            // In a file's path as in the name.
            let files = [FileInfo::new(vec!["plain".into(), name.into()], 1)];
            let item = Item {
                name: "plain",
                files: &files,
                ..item
            };
            let of = Fixture::of("plain", &[&format!("plain/{name}")], ContentType::Video);
            let held = rules(c.hits(&item));
            assert!(!held.is_empty(), "{name}");
            assert_eq!(rules(c.fixture_hits(&of)), held, "{name}");
        }
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(4000))]

        /// Extra tokens ([`Kind`]) only add evidence: the context and what
        /// an entry takes away read as they do without them, so every rule
        /// that hits still does. One that marks an age only adds ages.
        #[test]
        fn extra_tokens_only_add_evidence(
            words in proptest::collection::vec((
                proptest::sample::select({
                    let plain = ["lexa", "rolea", "medical", "documentary", "rated", "codex", "yo", "plain", "x264", "12", "9"];
                    let spelled = plain.iter().flat_map(|w| spellings(w).step_by(5).chain(digits_for_letters(w)));
                    plain.iter().map(|w| w.to_string()).chain(spelled).collect::<Vec<_>>()
                }),
                proptest::sample::select(vec![" ", ".", "-", "2", "\u{D7}"]),
            ), 1..10),
            entry in proptest::option::of(proptest::sample::select(vec!["lexa", "rolea", "medical"])),
        ) {
            let c = core();
            let text: String = words.iter().map(|(w, s)| format!("{w}{s}")).collect();
            let mut all = Vec::new();
            Tokenizer::default().text(&text, &mut all);
            let first: Vec<Token> = all.iter().filter(|t| !t.extra()).copied().collect();
            let neutral = Neutral {
                words: entry.iter().map(|w| term_hash(w)).fold(TermSet::default(), |mut s, h| {
                    s.insert(h);
                    s
                }),
                ..Neutral::default()
            };
            let of = |tokens: &[Token]| {
                let mut flags = Vec::new();
                c.flags_of(tokens, &mut flags);
                c.signals(tokens, &flags, &neutral, &mut Vec::new())
            };
            let (with, without) = (of(&all), of(&first));
            proptest::prop_assert_eq!(&with.context, &without.context);
            proptest::prop_assert_eq!(with.no_context, without.no_context);
            for (more, less) in [
                (&with.ages, &without.ages),
                (&with.roles, &without.roles),
                (&with.sexual, &without.sexual),
                (&with.codes, &without.codes),
            ] {
                proptest::prop_assert!(less.iter().all(|p| more.contains(p)), "{}", text);
            }
            for ct in [ContentType::Video, ContentType::Adult] {
                let rules = |s: &Signals| -> Vec<CoreRule> {
                    let explicit = !s.sexual.is_empty();
                    let hits = c.judge(&[(Field::Name, s.clone())], explicit, ct);
                    hits.iter().map(|h| h.rule).collect()
                };
                let (with, without) = (rules(&with), rules(&without));
                proptest::prop_assert!(without.iter().all(|r| with.contains(r)), "{}", text);
            }
        }
    }

    /// The most a text costs to judge is at least what it does with any of
    /// its words taken away, whether as evidence or as context.
    #[test]
    fn the_most_a_text_costs_covers_any_of_its_words() {
        let of = |ages, roles, sexual, context, no_context| Signals {
            ages: vec![0; ages],
            roles: vec![0; roles],
            sexual: vec![0; sexual],
            codes: Vec::new(),
            context: vec![0; context],
            no_context,
        };
        let cost = |s, most| pairing_work(&[(Field::Name, s)], most);
        // Around where a scan gives way to an index.
        for (ages, roles, sexual) in
            (0..14).flat_map(|a| (0..14).flat_map(move |r| (0..14).map(move |s| (a, r, s))))
        {
            let most = cost(of(ages, roles, sexual, 0, 2), true);
            for fewer in [0, 1, 2, 5] {
                for (a, r, s) in [
                    (ages, roles, sexual.saturating_sub(fewer)),
                    (ages, roles.saturating_sub(fewer), sexual),
                    (ages.saturating_sub(fewer), roles, sexual.saturating_sub(1)),
                ] {
                    for context in 0..=2 {
                        let some = cost(of(a, r, s, context, 0), false);
                        assert!(most >= some, "{ages} {roles} {sexual} / {a} {r} {s}");
                    }
                }
            }
        }
    }

    /// The Adult reading can add no hit stronger than any core pattern
    /// rule's: so a torrent a switched-on pattern rule holds needs no
    /// lookup to be held as strongly.
    #[test]
    fn the_adult_reading_adds_nothing_stronger_than_a_pattern_rule() {
        let pattern: Vec<CoreRule> = CoreRule::ALL
            .iter()
            .copied()
            .filter(|r| !r.floor() && *r != CoreRule::Cs0a)
            .collect();
        assert!(pattern.len() >= ADULT_READING_RULES.len());
        for added in ADULT_READING_RULES {
            assert!(pattern.contains(&added), "{added:?}");
            for rule in &pattern {
                assert!(
                    added.action() <= rule.action(),
                    "{added:?} acts more strongly than {rule:?}"
                );
            }
        }
    }

    /// A synthetic torrent for the Adult-reading properties: a name with
    /// a classifier adult signal, a counter word, and an age or child-role
    /// term `fill` words before a sexual term, the sexual term readable in
    /// the joined reading only, the earlier one only, or both.
    #[allow(clippy::too_many_arguments)]
    fn counted_name(
        adult: &str,
        counter: &str,
        next_to_evidence: bool,
        evidence: &str,
        fill: usize,
        reading: usize,
    ) -> String {
        let sexual = match reading {
            0 => "lexa".to_owned(),
            // Joined reading only: the mark is read as nothing.
            1 => "le\u{2065}xa".to_owned(),
            // Earlier reading only: the mark is read as a break.
            _ => "lexa\u{0605}plain".to_owned(),
        };
        let fill = vec!["plain"; fill].join(" ");
        let (before, after) = if next_to_evidence {
            (counter, "")
        } else {
            ("", counter)
        };
        format!("Title {adult} {before} {evidence} {fill} {sexual} {after}")
    }

    fn counted_item_files() -> Vec<FileInfo> {
        vec![
            FileInfo::new(vec!["Part 1.mp4".to_owned()], 1 << 30),
            FileInfo::new(vec!["notes.txt".to_owned()], 1),
        ]
    }

    fn adult_words() -> Vec<&'static str> {
        vec!["xxx", "porn milf", "nsfw milf"]
    }

    fn counter_words() -> Vec<&'static str> {
        vec!["documentary", "health", "lecture", "education", "tutorial"]
    }

    fn evidence_words() -> Vec<&'static str> {
        vec!["rolea", "15yo", "9 years old", "age 12", "16 y o"]
    }

    proptest! {
        /// A torrent the classifier would class as Adult but for counter
        /// words, in either reading, with marks or none, and with CS-2a
        /// and CS-4a each on or off: its verdict is the one it gets with
        /// the classifier always asked, an Adult rule where nothing else
        /// holds it. Its hits are the same too, except that where a
        /// switched-on rule already holds it the Adult reading's extra
        /// hits aren't listed.
        #[test]
        fn counters_dont_change_the_core_s_verdict(
            adult in prop::sample::select(adult_words()),
            counter in prop::sample::select(counter_words()),
            next_to_evidence in any::<bool>(),
            evidence in prop::sample::select(evidence_words()),
            fill in 0usize..=8,
            reading in 0usize..3,
            cs2a in any::<bool>(),
            cs4a in any::<bool>(),
        ) {
            let mut switches = Switches::default();
            switches.set(CoreRule::Cs2a, cs2a).unwrap();
            switches.set(CoreRule::Cs4a, cs4a).unwrap();
            let c = Core::new(core().lists().clone(), CsList::default(), switches);
            let name = counted_name(adult, counter, next_to_evidence, evidence, fill, reading);
            let files = counted_item_files();
            prop_assert!(lodestar_classify::counters_lowered(&name, &files), "{}", name);
            let classed = lodestar_classify::classify(&name, &files).content_type;
            prop_assert_ne!(classed, ContentType::Adult);
            let item = Item { hashes: &[], name: &name, files: &files, content_type: classed };
            let forced = || {
                let l = AdultLookup::default();
                l.ask_always();
                l
            };
            let verdict = c.verdict(&item);
            prop_assert_eq!(&verdict, &c.verdict_in(&item, &forced()), "{}", name);
            let rules = |hits: Vec<Hit>| hits.into_iter().map(|h| h.rule).collect::<Vec<_>>();
            let hits = rules(c.hits(&item));
            let all = rules(c.hits_in(&item, &forced()));
            let held = verdict.as_ref().is_some_and(|h| {
                !matches!(h.rule, CoreRule::Cs5a | CoreRule::Cs5b)
            });
            if held {
                prop_assert!(hits.iter().all(|r| all.contains(r)), "{}: {:?} {:?}", name, hits, all);
                prop_assert!(
                    all.iter().filter(|r| !hits.contains(r)).all(|r| ADULT_READING_RULES.contains(r)),
                    "{}: {:?} {:?}", name, hits, all
                );
            } else {
                prop_assert_eq!(&hits, &all, "{}", name);
                prop_assert!(
                    verdict.is_some_and(|h| matches!(h.rule, CoreRule::Cs5a | CoreRule::Cs5b)),
                    "{}: {:?}", name, hits
                );
            }
        }

        /// The classifier is asked only where a text pairs an age or role
        /// with a sexual term within the Adult window and no switched-on
        /// rule already holds the torrent, and its answer decides the
        /// reading.
        #[test]
        fn the_adult_reading_is_looked_up_where_it_can_change_a_hit(
            adult in prop::sample::select(adult_words()),
            counter in prop::option::of(prop::sample::select(counter_words())),
            next_to_evidence in any::<bool>(),
            evidence in prop::sample::select(evidence_words()),
            fill in 0usize..=16,
        ) {
            let c = core();
            let name = counted_name(adult, counter.unwrap_or(""), next_to_evidence, evidence, fill, 0);
            let files = counted_item_files();
            let classed = lodestar_classify::classify(&name, &files).content_type;
            let item = |content_type| Item { hashes: &[], name: &name, files: &files, content_type };
            let s = c.pattern_signals(&item(classed), &Neutral::default(), None);
            let as_adult = c.patterns(&item(ContentType::Adult), &Neutral::default(), None).0;
            let wide = classed != ContentType::Adult
                && as_adult.iter().any(|h| matches!(h.rule, CoreRule::Cs5a | CoreRule::Cs5b));
            let found = c.judge(&s.texts, s.explicit, classed);
            let held = found.iter().any(|h| h.on);
            let expected = wide && !held && lodestar_classify::counters_lowered(&name, &files);
            prop_assert_eq!(s.adult_reading, expected, "{}", name);
        }
    }
}
