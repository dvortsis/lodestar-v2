//! Peak memory of turning a downloaded list into what the store keeps:
//! decoding the body, parsing it and building the IP set, for every body
//! shape at the size limit.
//!
//! Memory is the process's resident set (`VmHWM` above `VmRSS` at the
//! start), reset before each measurement where Linux allows it, as in
//! `lodestar-metainfo`'s `tests/bound.rs`: no allocator hook (the
//! workspace forbids `unsafe`) and no new dependency. Each case runs in a
//! process of its own, so heap an earlier case freed doesn't count toward
//! its peak. Other platforms check the results only.
//!
//! The default limit is 16 MiB; `LIST_PEAK_MIB` sets another (256 is
//! the default size limit; it needs about 1 GiB free).

use std::io::Write;
use std::process::Command;
use std::sync::Mutex;

use lodestar_filter::lists::{self, DecodeError, Format, IpSet};

const MIB: usize = 1 << 20;

/// Set, to its name, in the process a case runs itself in.
const CHILD: &str = "LODESTAR_FILTER_LIST_PEAK_CHILD";

static SERIAL: Mutex<()> = Mutex::new(());

fn limit() -> usize {
    std::env::var("LIST_PEAK_MIB")
        .ok()
        .and_then(|v| v.parse::<usize>().ok())
        .unwrap_or(16)
        * MIB
}

fn status(key: &str) -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(key))?;
    let kib: usize = line.split_whitespace().nth(1)?.parse().ok()?;
    Some(kib * 1024)
}

/// Resets the peak to the current resident set (Linux 4.0+). Where that's
/// refused the peak stays the lifetime one, which only overstates.
fn reset_peak() {
    if std::path::Path::new("/proc/self/clear_refs").exists()
        && let Err(e) = std::fs::write("/proc/self/clear_refs", "5")
    {
        eprintln!("peak RSS not reset ({e}); the lifetime peak is checked");
    }
}

/// Runs `body` in a process of its own: this test binary run again for
/// test `name` alone.
fn in_own_process(name: &str, body: impl FnOnce()) {
    if std::env::var(CHILD).as_deref() == Ok(name) {
        body();
        return;
    }
    let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
    let exe = std::env::current_exe().expect("this test binary's path");
    let out = Command::new(exe)
        .args([name, "--exact", "--nocapture", "--test-threads=1"])
        .env(CHILD, name)
        .output()
        .expect("this test binary runs again");
    let stdout = String::from_utf8_lossy(&out.stdout);
    let stderr = String::from_utf8_lossy(&out.stderr);
    eprint!("{stderr}");
    assert!(
        out.status.success(),
        "{name} failed in its own process ({}):\n{stdout}\n{stderr}",
        out.status
    );
    assert!(
        stdout.contains("test result: ok. 1 passed"),
        "{name} didn't run in its own process:\n{stdout}\n{stderr}"
    );
}

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
    e.write_all(data).unwrap();
    e.finish().unwrap()
}

/// What a refresh does with a body: decode, then parse and encode it as
/// the store keeps it. Returns the entries kept.
fn refresh(body: Vec<u8>, max: usize) -> Result<usize, DecodeError> {
    let text = lists::decode(body, max)?;
    Ok(match lists::detect(&text) {
        Some(Format::Hashes) => lists::parse_hashes(&text).entries.concat().len() / 20,
        Some(f) => {
            let set = IpSet::new(lists::parse_ips(&text, f).entries);
            let n = set.len();
            drop(set.encode());
            n
        }
        None => 0,
    })
}

/// Measures a refresh of `body` and holds its peak above the body to
/// `bound` bytes.
fn measure(name: &str, body: Vec<u8>, max: usize, bound: usize) -> Result<usize, DecodeError> {
    let len = body.len();
    let before = status("VmRSS:");
    reset_peak();
    // The body moves into the refresh, as the download does.
    let r = refresh(body, max);
    let peak = status("VmHWM:");
    if let (Some(before), Some(peak)) = (before, peak) {
        let used = peak.saturating_sub(before);
        eprintln!(
            "{name}: limit {} MiB, body {} B, peak {} MiB above it ({:.2}× the limit), {r:?}",
            max / MIB,
            len,
            used / MIB,
            used as f64 / max as f64
        );
        assert!(
            used <= bound,
            "{name}: peak {} MiB above the body, bound {} MiB ({r:?})",
            used / MIB,
            bound / MIB
        );
    }
    r
}

/// Bytes that aren't text, as many as the limit allows.
fn non_text(max: usize) -> Vec<u8> {
    vec![0xff; max]
}

/// Text with a byte that isn't UTF-8 on every line, as an old list has
/// in its descriptions.
fn latin(max: usize) -> Vec<u8> {
    let line = b"\"Org \xe9tude\":10.0.0.0-10.0.0.255\n";
    line.repeat(max / line.len())
}

/// Decoding a body is held to the limit: the expanded body, which is the
/// text, with no copy (the plain body is the text itself).
fn decode_bound(max: usize) -> usize {
    max + 8 * MIB
}

#[test]
fn non_text_plain_bounded() {
    in_own_process("non_text_plain_bounded", || {
        let max = limit();
        let r = measure("non-text plain", non_text(max), max, 8 * MIB);
        assert_eq!(r, Err(DecodeError::NotText));
    });
}

#[test]
fn non_text_gzip_bounded() {
    in_own_process("non_text_gzip_bounded", || {
        let max = limit();
        let r = measure(
            "non-text gzip",
            gzip(&non_text(max)),
            max,
            decode_bound(max),
        );
        assert_eq!(r, Err(DecodeError::NotText));
    });
}

#[test]
fn latin_plain_bounded() {
    in_own_process("latin_plain_bounded", || {
        let max = limit();
        // The parsed ranges of one line each merge into one: what's held
        // past the text is the parse's list of ranges.
        let lines = max / 33;
        let parsed = lines.min(lists::MAX_ENTRIES) * 2 * std::mem::size_of::<lists::IpRange>();
        let r = measure("latin plain", latin(max), max, decode_bound(max) + parsed);
        assert_eq!(r, Ok(1));
    });
}

#[test]
fn latin_gzip_bounded() {
    in_own_process("latin_gzip_bounded", || {
        let max = limit();
        let lines = max / 33;
        let parsed = lines.min(lists::MAX_ENTRIES) * 2 * std::mem::size_of::<lists::IpRange>();
        let r = measure(
            "latin gzip",
            gzip(&latin(max)),
            max,
            decode_bound(max) + parsed,
        );
        assert_eq!(r, Ok(1));
    });
}

#[test]
fn ipv6_ranges_bounded() {
    in_own_process("ipv6_ranges_bounded", || {
        let max = limit();
        use std::fmt::Write;
        let mut v6 = String::new();
        let n = lists::MAX_ENTRIES.min(max / 26);
        for i in 0..n {
            // Every other /64, so no two merge.
            writeln!(v6, "2001:db8:{:x}:{:x}::/64", i >> 15, (i & 0x7fff) * 2).unwrap();
        }
        // The parse's ranges, and the set's ranges and its encoding.
        let parsed = n * (2 * std::mem::size_of::<lists::IpRange>() + 2 * 33);
        let r = measure(
            "ipv6 ranges",
            v6.into_bytes(),
            max,
            decode_bound(max) + parsed,
        );
        assert_eq!(r, Ok(n));
    });
}
