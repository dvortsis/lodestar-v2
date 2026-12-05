//! A parse's reserve, measured: preparing a fetched dict (the parse, then
//! the store's preparing, raw archive on or off) grows the process's peak
//! resident set by no more than the parse pool reserves for it, for
//! generated dicts of mixed shapes. Linux only (`/proc/self`); the
//! workspace forbids `unsafe`, and so a counting allocator.
//!
//! Each shape is measured in a process of its own (this binary run again
//! for one shape), so no memory an earlier one freed is reused unseen.

use std::process::Command;

use lodestar_pipeline::parse::{Parses, reserve};
use lodestar_store::Preparer;

const MIB: usize = 1 << 20;
/// Growth allowed past the reserve: the allocator's and the runtime's.
const SLACK: usize = 8 * MIB;
const SHAPE: &str = "LODESTAR_PARSE_RESERVE_SHAPE";

/// A small deterministic generator, so a failure names its shape.
struct Seeded(u64);

impl Seeded {
    fn next(&mut self, below: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % below
    }
}

/// A v1 info dict written straight to bytes: `files` files of `segs` path
/// segments of `seg` bytes (after a unique first one) and `pieces` bytes of
/// piece hashes.
fn dict(files: usize, segs: usize, seg: usize, pieces: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(files * (24 + segs * (seg + 3)) + pieces + 64);
    out.extend_from_slice(b"d5:filesl");
    for i in 0..files {
        out.extend_from_slice(b"d6:lengthi1e4:pathl");
        let id = i.to_string();
        out.extend_from_slice(format!("{}:{id}", id.len()).as_bytes());
        for _ in 0..segs {
            out.extend_from_slice(format!("{seg}:").as_bytes());
            out.extend(std::iter::repeat_n(b'a', seg));
        }
        out.extend_from_slice(b"ee");
    }
    out.extend_from_slice(b"e4:name1:n12:piece lengthi16384e6:pieces");
    out.extend_from_slice(format!("{pieces}:").as_bytes());
    out.extend(std::iter::repeat_n(0u8, pieces));
    out.push(b'e');
    out
}

fn status(key: &str) -> Option<usize> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    let line = status.lines().find(|l| l.starts_with(key))?;
    Some(line.split_whitespace().nth(1)?.parse::<usize>().ok()? * 1024)
}

/// Resets the peak to what's resident now (Linux 4.0+).
fn reset_peak() -> bool {
    std::fs::write("/proc/self/clear_refs", "5").is_ok()
}

/// Run by [`a_parse_holds_at_most_its_reserve`] in a process of its own:
/// prepares one shape and prints how much the peak grew.
#[test]
fn measure_one_shape() {
    let Ok(shape) = std::env::var(SHAPE) else {
        return;
    };
    let v: Vec<usize> = shape.split(',').map(|n| n.parse().unwrap()).collect();
    let (files, segs, seg, pieces, archive) = (v[0], v[1], v[2], v[3], v[4] == 1);
    let raw = dict(files, segs, seg, pieces);
    let parses = Parses::main(64 << 20);
    let mut preparer = Preparer::from_dict(None, 3, archive);
    let reserved = reserve(parses.limits(), raw.len());
    let before = status("VmRSS:").unwrap();
    assert!(reset_peak());
    {
        let (info, held) = parses.info(&raw).expect("parses");
        let prepared = preparer.prepare(&info, Some(&raw)).expect("prepares");
        drop((prepared, info, held));
    }
    let grew = status("VmHWM:").unwrap().saturating_sub(before);
    println!("GREW {grew} RESERVED {reserved}");
}

#[test]
fn a_parse_holds_at_most_its_reserve() {
    if std::env::var(SHAPE).is_ok() || std::fs::metadata("/proc/self/clear_refs").is_err() {
        return;
    }
    let exe = std::env::current_exe().unwrap();
    let mut rng = Seeded(0x9e37_79b9_7f4a_7c15);
    for i in 0..12 {
        let files = 1 + rng.next(150_000) as usize;
        let segs = 1 + rng.next(8) as usize;
        let seg = 1 + rng.next(12) as usize;
        let pieces = 20 * rng.next(50_000) as usize;
        let archive = i % 2;
        let shape = format!("{files},{segs},{seg},{pieces},{archive}");
        let out = Command::new(&exe)
            .args([
                "--exact",
                "measure_one_shape",
                "--nocapture",
                "--test-threads=1",
            ])
            .env(SHAPE, &shape)
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success(), "{shape}: {stdout}");
        let line = stdout
            .lines()
            .find_map(|l| l.find("GREW ").map(|i| &l[i..]))
            .unwrap_or_else(|| panic!("{shape}: {stdout}"));
        let n: Vec<usize> = line
            .split_whitespace()
            .filter_map(|w| w.parse().ok())
            .collect();
        let (grew, reserved) = (n[0], n[1]);
        assert!(
            grew <= reserved + SLACK,
            "{shape}: grew {} MiB, reserved {} MiB",
            grew / MIB,
            reserved / MIB
        );
    }
}
