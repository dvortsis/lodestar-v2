//! What this release leaves out: workers and companions come with 1.0
//! (docs/decisions/2026-12-22-R-sec-cut.md, D3 and D8).
//!
//! A release is built without the `later` feature, as it is without
//! `fixture`. Then:
//!
//! - `[cluster] enabled = true` is refused at load;
//! - `lodestar worker` and `lodestar companion` refuse, and so does the
//!   Windows service when it's told to run a worker;
//! - no companion manager starts, and every route under `/workers` and
//!   `/companions` is refused but the empty list of workers;
//! - `/system` reports both as off with no count, which is how the web
//!   page leaves their screens out.
//!
//! The release smokes check real release builds (`packaging/smoke/`).

/// Whether this build has workers and companions.
pub const LATER: bool = cfg!(feature = "later");

/// What `lodestar worker` prints (exit status 3, refused), and why
/// `[cluster] enabled = true` stops the start.
pub const WORKERS: &str =
    "workers come with a later version, Lodestar 1.0. This version doesn't have them";
/// What `lodestar companion` prints (exit status 3).
pub const COMPANIONS: &str =
    "companions come with a later version, Lodestar 1.0. This version doesn't have them";
