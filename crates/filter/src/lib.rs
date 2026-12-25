//! Content filtering (architecture §20): the rule engine that replaces
//! the hash-only blocklist.
//!
//! This crate holds the parts that judge a single torrent:
//! - [`normalize`]: text to hashed tokens, resistant to look-alike
//!   letters, invisible characters, letter-for-number swaps and
//!   spelled-out words;
//! - [`TermSet`]: hashed term lists, so the core's lists and fixtures
//!   carry no indicative text;
//! - [`payload_sig`]: the payload signature CS-8a matches reposts by;
//! - [`Core`]: the child-safety core with its locked floor, switches and
//!   built-in exceptions.
//!
//! It's pure and CPU-only. Rules run in prepare on the worker and again,
//! authoritatively, at commit (§19.4).

pub mod clock_terms;
mod core;
pub mod corpus;
mod engine;
mod fasttok;
pub mod flood;
mod hash;
mod held;
pub mod lists;
pub mod load;
pub mod log_events;
mod matcher;
pub mod memory;
pub mod normalize;
pub mod packs;
mod payload;
mod prefilter;
pub mod readings;
pub mod reclassify;
mod rules;
mod seal;
pub mod spam_sigs;
pub mod strictness;
mod work;

pub use crate::core::{
    Action, BUDGET, CORE_VERSION, Core, CoreRule, CsList, Evidence, Field, Fixture, Hit, Item,
    Lists, Locked, MAX_FILES, Origin, Switches, VIEW_BUDGET_SCALE, read_cost, read_whole_by_v1,
    rejudge_first, too_large, with_budget_scale,
};
pub use engine::{Decision, Engine, Handle, ListLayer, RuleRef, Trail, Verdict, stricter};
pub use hash::{TermSet, TermSetError, term_hash};
pub use held::{HeldSet, Pending};
pub use matcher::{Doc, Facts, MATCH_FILES, turns_on_files, waits_for_files};
pub use packs::{Pack, PackRule, PackSwitches};
pub use payload::{PayloadSig, SPECIFIC_BYTES, SPECIFIC_FILES, payload_sig, payload_sig_by_flags};
pub use prefilter::RuleList;
pub use rules::{
    Allow, ClassRule, ClassRules, Exception, Invalid, MAX_CLASS_RULES, Match, Override,
    OverrideList, Strength, UserRule,
};
pub use seal::{SealError, Sealer};
