//! What this release leaves out: workers and companions come with 1.0
//! (docs/decisions/2026-12-22-R-sec-cut.md, D3).
//!
//! A release is built without the `later` feature, as it is without
//! `fixture`. Then `[cluster] enabled = true` is refused at load, no
//! companion manager starts (`/companions` answers `503
//! companions_unavailable`), `/workers` has nothing behind it, `lodestar worker` and `lodestar companion`
//! refuse, every other route under `/workers` and `/companions` is
//! refused, and `/system` reports both as off with no count, which is how
//! the web page leaves their screens out. The release smokes check a real
//! release build (`packaging/smoke/flow.py later`).

/// Whether this build has workers and companions.
pub const LATER: bool = cfg!(feature = "later");

/// What `lodestar worker` prints (exit status 3, refused), and why
/// `[cluster] enabled = true` stops the start.
pub const WORKERS: &str =
    "workers come with a later version, Lodestar 1.0. This version doesn't have them";
/// What `lodestar companion` prints (exit status 3).
pub const COMPANIONS: &str =
    "companions come with a later version, Lodestar 1.0. This version doesn't have them";
