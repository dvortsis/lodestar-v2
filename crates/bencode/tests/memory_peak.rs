//! A budgeted decode's memory, measured: the process's peak resident set
//! grows by no more than the slot budget (plus allocator slack), for
//! generated inputs of the smallest values, which take the most slots per
//! input byte. Linux only (`/proc/self/status`); the workspace forbids
//! `unsafe`, and so a counting allocator. This file holds one test, so no
//! other test's allocations land in the process count.

use lodestar_bencode::{DecodeOptions, ErrorKind, Limits, decode_sized};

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
    // Wide lists of two-byte values: 4 MiB of input, which unbudgeted would
    // take tens of times its size in slots.
    let shapes: [(&str, Vec<u8>); 3] = [
        ("empty lists", {
            let mut v = vec![b'l'];
            v.extend(std::iter::repeat_n(*b"le", 2 * MIB).flatten());
            v.push(b'e');
            v
        }),
        ("empty strings", {
            let mut v = vec![b'l'];
            v.extend(std::iter::repeat_n(*b"0:", 2 * MIB).flatten());
            v.push(b'e');
            v
        }),
        ("dict of empty keys", {
            let mut v = vec![b'l'];
            for i in 0..(MIB / 2) {
                v.extend_from_slice(format!("d{}:{i}0:e", i.to_string().len()).as_bytes());
            }
            v.push(b'e');
            v
        }),
    ];
    for (what, raw) in shapes {
        for per_byte in [4, 10] {
            let max = raw.len() * per_byte;
            let opts = DecodeOptions::lenient()
                .with_limits(limits)
                .with_max_bytes(max);
            let before = status("VmRSS:");
            let reset = reset_peak();
            let result = decode_sized(&raw, &opts).map(|(_, n)| n);
            if let Ok(n) = &result {
                assert!(*n <= max, "{what}: counted {n} over {max}");
            } else {
                assert_eq!(result.unwrap_err().kind, ErrorKind::MemoryLimit, "{what}");
            }
            if let (true, Some(before), Some(peak)) = (reset, before, status("VmHWM:")) {
                let grew = peak.saturating_sub(before);
                assert!(
                    grew <= max + SLACK,
                    "{what} at {per_byte}x: grew {} MiB, budget {} MiB",
                    grew / MIB,
                    max / MIB
                );
            }
        }
    }
}
