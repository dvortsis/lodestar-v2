//! A parse's reserve, measured: preparing a fetched dict (the parse, then
//! the store's preparing, raw archive on or off) grows the process's peak
//! resident set by no more than the parse pool reserves for it, for
//! generated dicts of mixed shapes. What follows (the file list, the
//! enrichment and the judgment) grows it by no more than the prepared
//! result's weight ([`Weigh`](lodestar_pipeline::stages::Weigh)) adds to
//! the prepared torrent's, so the bytes a result is charged for downstream
//! are a true upper bound. Linux only (`/proc/self`); the workspace forbids
//! `unsafe`, and so a counting allocator.
//!
//! Each shape is measured in a process of its own (this binary run again
//! for one shape), so no memory an earlier one freed is reused unseen.

use std::process::Command;

use lodestar_filter::{Facts, Item, Trail};
use lodestar_pipeline::parse::{Parses, reserve};
use lodestar_pipeline::stages::{Results, alloc, prepared_weight};
use lodestar_store::{Prepared, Preparer};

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
/// piece hashes. With `legacy`, the segments are GBK text, so the torrent
/// has another reading to judge.
fn dict(files: usize, segs: usize, seg: usize, pieces: usize, legacy: bool) -> Vec<u8> {
    let mut out = Vec::with_capacity(files * (24 + segs * (seg + 3)) + pieces + 64);
    out.extend_from_slice(b"d5:filesl");
    for i in 0..files {
        out.extend_from_slice(b"d6:lengthi1e4:pathl");
        let id = i.to_string();
        out.extend_from_slice(format!("{}:{id}", id.len()).as_bytes());
        for _ in 0..segs {
            if legacy {
                let n = seg.div_ceil(2);
                out.extend_from_slice(format!("{}:", 2 * n).as_bytes());
                for _ in 0..n {
                    out.extend_from_slice(&[0xb0, 0xa1]);
                }
            } else {
                out.extend_from_slice(format!("{seg}:").as_bytes());
                out.extend(std::iter::repeat_n(b'a', seg));
            }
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

/// The heap the prepared torrent holds before its file list, enrichment
/// and judgment are added.
fn torrent_heap(t: &Prepared) -> usize {
    let vec = |v: &Option<Vec<u8>>| v.as_ref().map_or(0, |v| alloc(v.capacity()));
    alloc(t.name.capacity())
        + t.name_raw.as_ref().map_or(0, |(v, _)| alloc(v.capacity()))
        + alloc(t.files.data.capacity())
        + vec(&t.extra)
        + vec(&t.raw)
}

/// What the prepare stage does with a prepared torrent: its file list,
/// its enrichment and its judgment.
fn finish(
    engine: &lodestar_filter::Engine,
    info: &lodestar_metainfo::Info,
    prepared: &mut Prepared,
    adult: bool,
) -> (
    Vec<lodestar_classify::FileInfo>,
    lodestar_classify::Classification,
    lodestar_filter::Verdict,
    Trail,
) {
    let files = lodestar_pipeline::enrich::file_infos(
        &info.files,
        info.path_encoding,
        lodestar_classify::payload::Layout::of(info),
    );
    let (enriched, class) = lodestar_pipeline::enrich::enrich_infos(&prepared.name, &files);
    prepared.enrichment = Some(enriched);
    let hashes: Vec<[u8; 20]> = prepared.swarm_hashes().map(|h| h.0).collect();
    let facts = Facts {
        class: &class,
        size: prepared.size,
        piece_len: prepared.piece_len,
        flags: prepared.flags,
        discovered_at: 0,
        now: 0,
    };
    let item = Item {
        hashes: &hashes,
        name: &prepared.name,
        files: &files,
        content_type: class.content_type,
    };
    // Every other shape takes an always-adult source's route.
    let mut trail = Trail::default();
    let other =
        lodestar_pipeline::readings::Other::of(&prepared.name, &files, prepared.legacy_encoding());
    let (verdict, _) = lodestar_pipeline::source_adult::judge_kept(
        engine,
        &item,
        &facts,
        adult,
        0,
        Some(&mut trail),
        &other,
    );
    drop(hashes);
    (files, class, verdict, trail)
}

/// Run by [`a_parse_holds_at_most_its_reserve`] in a process of its own:
/// prepares one shape, then enriches and judges it as the prepare stage
/// does, and prints how much the peak grew in each part and what bounds
/// each.
#[test]
fn measure_one_shape() {
    let Ok(shape) = std::env::var(SHAPE) else {
        return;
    };
    let v: Vec<usize> = shape.split(',').map(|n| n.parse().unwrap()).collect();
    let (files, segs, seg, pieces, archive) = (v[0], v[1], v[2], v[3], v[4] == 1);
    let raw = dict(files, segs, seg, pieces, v[5] == 1);
    let parses = Parses::main(64 << 20);
    let mut preparer = Preparer::from_dict(None, 3, archive);
    let reserved = reserve(parses.limits(), raw.len());
    // The filter's own one-time setup isn't the torrent's: done first.
    let engine = lodestar_pipeline::default_filter().current();
    {
        let small = dict(2, 1, 1, 20, false);
        let (info, _held) = parses.info(&small).expect("parses");
        let mut prepared = preparer.prepare(&info, Some(&small)).expect("prepares");
        drop(finish(&engine, &info, &mut prepared, archive));
    }
    let before = status("VmRSS:").unwrap();
    assert!(reset_peak());
    let (info, held) = parses.info(&raw).expect("parses");
    let mut prepared = preparer.prepare(&info, Some(&raw)).expect("prepares");
    let grew = status("VmHWM:").unwrap().saturating_sub(before);

    // The rest of the prepare stage's work on it, measured on its own.
    let pre = torrent_heap(&prepared);
    let before = status("VmRSS:").unwrap();
    assert!(reset_peak());
    let (files, class, verdict, trail) = finish(&engine, &info, &mut prepared, archive);
    let judged = status("VmHWM:").unwrap().saturating_sub(before);
    let weighs = size_of::<Results>() + prepared_weight(&prepared, &files, &class, &verdict);
    drop((prepared, files, class, verdict, trail, info, held));
    println!(
        "GREW {grew} RESERVED {reserved} JUDGED {judged} ADDS {}",
        weighs.saturating_sub(pre)
    );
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
        let legacy = (i / 2) % 2;
        let shape = format!("{files},{segs},{seg},{pieces},{archive},{legacy}");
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
        let (grew, reserved, judged, adds) = (n[0], n[1], n[2], n[3]);
        assert!(
            grew <= reserved + SLACK,
            "{shape}: grew {} MiB, reserved {} MiB",
            grew / MIB,
            reserved / MIB
        );
        assert!(
            judged <= adds + SLACK,
            "{shape}: judging grew {} MiB, its weight adds {} MiB",
            judged / MIB,
            adds / MIB
        );
    }
}
