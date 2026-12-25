//! What a remote worker holds of torrents, from the parse to the result
//! being sent, sealing included, is within its room ([`WORKER_ROOM`]): the
//! live bytes, counted by the allocator, for generated torrents of every
//! text, word length, depth and size, alone and in a row. What's too much
//! for it is left to the main node.
//!
//! zstd's memory isn't Rust's, so it isn't counted here: the store's own
//! tests hold its contexts to what the room has for them.

mod room;

use lodestar_pipeline::parse::{WORKER_KEPT, WORKER_ROOM, WORKER_TORRENT};
use room::Case;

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
    let (mut sent, mut left) = (0, 0);
    for (n, measured) in Case::measure_all("measure_one_case").iter().enumerate() {
        let [live, s, l, hidden, all] = measured[..] else {
            panic!("five numbers");
        };
        // Nothing was left: the folders' list was made whole.
        let live = if l == 0 { live + hidden } else { live };
        let room = if all == 1 {
            WORKER_TORRENT
        } else {
            WORKER_ROOM - WORKER_KEPT
        };
        assert!(live <= room, "case {n} is past its room");
        (sent, left) = (sent + s, left + l);
    }
    // Both ends were measured.
    assert!(sent > 0 && left > 0, "{sent} sent, {left} left");
}
