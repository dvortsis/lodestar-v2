//! A budgeted decode's memory, measured: the process's peak resident set
//! grows by no more than the budget (plus allocator slack), for generated
//! inputs of mixed shapes. Linux only (`/proc/self/status`); the workspace
//! forbids `unsafe`, and so a counting allocator. This file holds one test,
//! so no other test's allocations land in the process count.

use lodestar_bencode::{DecodeOptions, ErrorKind, Limits, decode_sized};

mod common;
use common::{Seeded, input};

const MIB: usize = 1 << 20;
/// Growth allowed past the budget: the frame stack and allocator slack.
const SLACK: usize = 8 * MIB;

fn status(key: &str) -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(key))?;
    Some(line.split_whitespace().nth(1)?.parse::<usize>().ok()? * 1024)
}

/// Resets the peak to what's resident now (Linux 4.0+).
fn reset_peak() -> bool {
    std::fs::write("/proc/self/clear_refs", "5").is_ok()
}

#[test]
fn a_budgeted_decode_holds_at_most_its_budget() {
    let limits = Limits {
        max_depth: 64,
        max_items: 50_000_000,
    };
    let mut rng = Seeded(0x5eed);
    for _ in 0..6 {
        let count = 200_000 + rng.next(1_800_000) as usize;
        let depth = 1 + rng.next(48) as usize;
        let raw = input(count, depth, rng.next(2) == 0);
        for per_byte in [4, 10, 32] {
            let max = raw.len() * per_byte;
            let opts = DecodeOptions::lenient()
                .with_limits(limits)
                .with_max_bytes(max);
            let before = status("VmRSS:");
            let reset = reset_peak();
            match decode_sized(&raw, &opts) {
                Ok((_, n)) => assert!(n <= max, "counted {n} over {max}"),
                Err(e) => assert_eq!(e.kind, ErrorKind::MemoryLimit),
            }
            if let (true, Some(before), Some(peak)) = (reset, before, status("VmHWM:")) {
                let grew = peak.saturating_sub(before);
                assert!(
                    grew <= max + SLACK,
                    "{count} values, depth {depth}, {per_byte}x: grew {} MiB, budget {} MiB",
                    grew / MIB,
                    max / MIB
                );
            }
        }
    }
}
