//! How far the cases of `worker_room.rs` grow a worker's resident set
//! under the allocator the program ships with, which keeps some of what's
//! freed. Linux only (`/proc/self`), as `parse_reserve.rs` is.

mod room;

use lodestar_pipeline::parse::WORKER_ROOM;
use room::Case;

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The most the resident set may grow: one and a half times the room, with
/// the purge delay a worker runs with.
const GROWTH: usize = WORKER_ROOM + WORKER_ROOM / 2;

fn status(key: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with(key)).unwrap();
    let kib = line.split_whitespace().nth(1).unwrap();
    kib.parse::<usize>().unwrap() * 1024
}

#[test]
fn measure_one_case() {
    let Some(case) = Case::asked() else {
        return;
    };
    room::measure(
        case,
        || {
            let before = status("VmRSS:");
            std::fs::write("/proc/self/clear_refs", "5").unwrap();
            before
        },
        |before| status("VmHWM:").saturating_sub(before),
    );
}

#[test]
fn a_workers_resident_set_grows_within_bounds() {
    if Case::asked().is_some() || std::fs::metadata("/proc/self/clear_refs").is_err() {
        return;
    }
    for (n, measured) in Case::measure_all("measure_one_case").iter().enumerate() {
        let grew = measured[0];
        assert!(grew <= GROWTH, "case {n} is past its bound");
    }
}
