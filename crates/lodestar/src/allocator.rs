//! How long the allocator keeps freed memory
//! (`docs/decisions/2026-12-25-X-worker-memory-return.md` for the worker,
//! `docs/decisions/2026-12-27-X-serve-memory-return.md` for `serve`).
//!
//! mimalloc gives freed pages back to the system a second after they were
//! freed. What's freed in that second stays resident. On Linux both long
//! runs use a shorter delay: `serve`'s supervisor sets the variable for its
//! `--child`, and `lodestar worker` starts itself again once with it.
//! mimalloc reads it before `main`, and setting it from Rust would need
//! `unsafe`, so only a process about to start can be given it.

use std::ffi::OsString;

/// mimalloc's own option: the delay in milliseconds.
pub const PURGE_DELAY: &str = "MIMALLOC_PURGE_DELAY";

/// The same option under its older name, which mimalloc still reads.
const PURGE_DELAY_OLD: &str = "MIMALLOC_RESET_DELAY";

/// `serve`'s value: 10 ms saves a little more memory, but storing torrents
/// as fast as possible is then about 10% slower.
pub const SERVE_MS: &str = "100";

/// A worker's value: its memory limit was measured with it, and it stores
/// nothing itself.
pub const WORKER_MS: &str = "10";

/// `ms`, or `None` where one of `set`, the names of the variables a process
/// would inherit, sets the delay already: by you, or by a start before this
/// one. mimalloc takes its variables in any case. Linux only, where it was
/// measured.
fn unless_set(ms: &'static str, set: impl IntoIterator<Item = OsString>) -> Option<&'static str> {
    let is_set = |k: OsString| {
        [PURGE_DELAY, PURGE_DELAY_OLD]
            .iter()
            .any(|n| k.eq_ignore_ascii_case(n))
    };
    (cfg!(target_os = "linux") && !set.into_iter().any(is_set)).then_some(ms)
}

/// The [`PURGE_DELAY`] to start a process with that inherits this one's
/// environment: `ms` ([`SERVE_MS`] or [`WORKER_MS`]), or `None` where it's
/// set already.
pub fn purge_delay(ms: &'static str) -> Option<&'static str> {
    unless_set(ms, std::env::vars_os().map(|(k, _)| k))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Set once, and never over your own, whatever the variable's case.
    #[test]
    fn the_delay_is_set_once_and_never_over_yours() {
        for ms in [SERVE_MS, WORKER_MS] {
            let of = |set: &[&str]| unless_set(ms, set.iter().map(OsString::from));
            let ours = cfg!(target_os = "linux").then_some(ms);
            assert_eq!(of(&["PATH", "MIMALLOC_ALLOW_THP"]), ours);
            for yours in [PURGE_DELAY, "mimalloc_purge_delay", PURGE_DELAY_OLD] {
                assert_eq!(of(&["PATH", yours]), None, "{yours}");
            }
        }
    }
}
