//! What a remote worker holds of torrents, from the parse to the result
//! being sent, sealing included, is within its room ([`WORKER_ROOM`]): the
//! live bytes, counted by the allocator, for generated file lists of every
//! text, word length, depth and size, alone and three in a row. What's too
//! much for it is left to the main node.

mod room;

use lodestar_pipeline::parse::WORKER_ROOM;
use room::{Case, MIB};

#[global_allocator]
static ALLOC: dhat::Alloc = dhat::Alloc;

#[test]
fn measure_one_case() {
    let Some(case) = Case::asked() else {
        return;
    };
    room::measure(
        case,
        // Counts only what's allocated from here on.
        || {
            dhat::Profiler::builder()
                .testing()
                .trim_backtraces(Some(1))
                .build()
        },
        |_counting| dhat::HeapStats::get().max_bytes,
    );
}

#[test]
fn a_worker_keeps_to_its_room() {
    if Case::asked().is_some() {
        return;
    }
    let (mut most, mut sent, mut left) = (0, 0, 0);
    for case in Case::all() {
        let [live, s, l, hidden] = case.measured("measure_one_case")[..] else {
            panic!("four numbers");
        };
        // Nothing was left: the folders' list was made whole.
        let live = if l == 0 { live + hidden } else { live };
        assert!(
            live <= WORKER_ROOM,
            "{case}: {live} bytes, of {}",
            WORKER_ROOM
        );
        most = most.max(live);
        (sent, left) = (sent + s, left + l);
    }
    println!(
        "{:.1} MiB at most, {sent} sent, {left} left",
        most as f64 / MIB as f64
    );
    // Both ends were measured.
    assert!(sent > 0 && left > 0, "{sent} sent, {left} left");
}
