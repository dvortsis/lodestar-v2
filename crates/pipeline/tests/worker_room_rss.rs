//! How far the shapes of `worker_room.rs` grow a worker's resident set
//! under the allocator the program ships with, which keeps some of what's
//! freed. Linux only (`/proc/self`), as `parse_reserve.rs` is.

mod room;

use lodestar_pipeline::parse::WORKER_ROOM;
use room::{MIB, Shape};

#[global_allocator]
static ALLOC: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// The most the resident set may grow: three times the room. Measured
/// 2026-12-24, over several thousand generated shapes: 84 MiB at most. It
/// varies by some 25 MiB between runs of one shape.
const GROWTH: usize = 3 * WORKER_ROOM;

fn status(key: &str) -> usize {
    let status = std::fs::read_to_string("/proc/self/status").unwrap();
    let line = status.lines().find(|l| l.starts_with(key)).unwrap();
    let kib = line.split_whitespace().nth(1).unwrap();
    kib.parse::<usize>().unwrap() * 1024
}

#[test]
fn measure_one_shape() {
    let Some(shape) = Shape::asked() else {
        return;
    };
    room::measure(
        shape,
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
    if Shape::asked().is_some() || std::fs::metadata("/proc/self/clear_refs").is_err() {
        return;
    }
    let mut most = 0;
    for shape in Shape::all() {
        let grew = shape.measured("measure_one_shape")[0];
        assert!(grew <= GROWTH, "{shape}: {grew} bytes, of {GROWTH}");
        most = most.max(grew);
    }
    println!("{:.1} MiB at most", most as f64 / MIB as f64);
}
