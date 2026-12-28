//! The allocator settings `lodestar serve` runs with, for a benchmark that
//! stands in for it (X-bench-10m-honest).
//!
//! `serve`'s supervisor starts the process that does the work with two of
//! mimalloc's variables set: freed memory goes back to the system after
//! [`PURGE_DELAY_MS`] (`crates/lodestar/src/allocator.rs`), and no huge
//! pages (`thp.rs`). mimalloc reads them before `main`, and setting a
//! variable from Rust needs `unsafe`, so a benchmark starts itself again
//! once with them, as `lodestar worker` does. Linux only, as there.

use std::ffi::OsStr;

const PURGE_DELAY: &str = "MIMALLOC_PURGE_DELAY";
/// The same option's older name, which mimalloc still reads.
const PURGE_DELAY_OLD: &str = "MIMALLOC_RESET_DELAY";
/// `serve`'s delay (`SERVE_MS`), in milliseconds.
pub const PURGE_DELAY_MS: &str = "100";
const ALLOW_THP: &str = "MIMALLOC_ALLOW_THP";

/// The variables to add to an environment that holds `set`: none that you
/// set already, in any letter case, since mimalloc takes them in any.
fn missing<'a>(set: impl Iterator<Item = &'a OsStr>) -> Vec<(&'static str, &'static str)> {
    let (mut delay, mut huge) = (true, true);
    for name in set {
        delay &= ![PURGE_DELAY, PURGE_DELAY_OLD]
            .iter()
            .any(|n| name.eq_ignore_ascii_case(n));
        huge &= !name.eq_ignore_ascii_case(ALLOW_THP);
    }
    let mut out = Vec::new();
    if delay {
        out.push((PURGE_DELAY, PURGE_DELAY_MS));
    }
    if huge {
        out.push((ALLOW_THP, "0"));
    }
    out
}

/// Starts this program again in its place with what's [`missing`]. Call it
/// first in `main`. It returns when nothing is missing (the second start,
/// or variables of your own), when the start failed (it says so), and
/// anywhere but on Linux.
pub fn restart_as_serve() {
    if !cfg!(target_os = "linux") {
        return;
    }
    let set: Vec<_> = std::env::vars_os().map(|(name, _)| name).collect();
    let add = missing(set.iter().map(AsRef::as_ref));
    if !add.is_empty() {
        let error = start_again(&add);
        eprintln!("warning: can't start again with serve's allocator settings: {error}");
    }
}

/// Runs this program in place of this process, with `add` in its
/// environment: returns only if that failed.
#[cfg(unix)]
fn start_again(add: &[(&str, &str)]) -> std::io::Error {
    use std::os::unix::process::CommandExt;
    match std::env::current_exe() {
        Ok(exe) => std::process::Command::new(exe)
            .args(std::env::args_os().skip(1))
            .envs(add.iter().copied())
            .exec(),
        Err(e) => e,
    }
}

/// No `exec` here, and nothing asks for one ([`restart_as_serve`]).
#[cfg(not(unix))]
fn start_again(_add: &[(&str, &str)]) -> std::io::Error {
    std::io::ErrorKind::Unsupported.into()
}

/// How this process gives freed memory back, for the report's reader.
pub fn describe() -> String {
    let value = |names: &[&str]| {
        std::env::vars_os()
            .find(|(name, _)| names.iter().any(|n| name.eq_ignore_ascii_case(n)))
            .map(|(_, value)| value.to_string_lossy().into_owned())
    };
    match value(&[PURGE_DELAY, PURGE_DELAY_OLD]) {
        Some(ms) => format!("mimalloc, freed memory given back after {ms} ms"),
        None => "mimalloc, at its own settings".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_missing_is_added() {
        let of = |set: &[&str]| missing(set.iter().map(OsStr::new));
        let delay = (PURGE_DELAY, "100");
        let huge = (ALLOW_THP, "0");
        assert_eq!(of(&["PATH"]), [delay, huge]);
        for yours in [PURGE_DELAY, "mimalloc_purge_delay", PURGE_DELAY_OLD] {
            assert_eq!(of(&[yours]), [huge], "{yours}");
            assert_eq!(of(&[yours, ALLOW_THP]), [], "{yours}");
        }
        assert_eq!(of(&["mimalloc_allow_thp"]), [delay]);
    }

    /// `serve`'s values live in the binary crate, out of reach of an
    /// import: read from its source, so a change there fails here.
    #[test]
    fn the_values_are_serves() {
        let source = |file: &str| {
            let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../crates/lodestar/src")
                .join(file);
            std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()))
        };
        let allocator = source("allocator.rs");
        for line in [
            format!("pub const PURGE_DELAY: &str = \"{PURGE_DELAY}\";"),
            format!("const PURGE_DELAY_OLD: &str = \"{PURGE_DELAY_OLD}\";"),
            format!("pub const SERVE_MS: &str = \"{PURGE_DELAY_MS}\";"),
        ] {
            assert!(
                allocator.contains(&line),
                "allocator.rs no longer has {line}"
            );
        }
        let thp = source("thp.rs");
        for part in [
            format!("pub const MIMALLOC_ENV: &str = \"{ALLOW_THP}\";"),
            "Some((MIMALLOC_ENV, \"0\"))".to_owned(),
        ] {
            assert!(thp.contains(&part), "thp.rs no longer has {part}");
        }
        assert!(source("main.rs").contains("static GLOBAL: mimalloc::MiMalloc"));
    }
}
