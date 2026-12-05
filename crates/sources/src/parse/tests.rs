use std::sync::mpsc;
use std::thread;

use proptest::prelude::*;

use super::*;

/// A v1 info dict written straight to bytes: `files` files of `segs` path
/// segments of `seg` bytes each (after a unique first one), a name of
/// `name` bytes and `pieces` bytes of piece hashes.
pub(crate) fn dict(files: usize, segs: usize, seg: usize, name: usize, pieces: usize) -> Vec<u8> {
    let mut out = b"d5:filesl".to_vec();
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
    out.extend_from_slice(format!("e4:name{name}:").as_bytes());
    out.extend(std::iter::repeat_n(b'n', name));
    out.extend_from_slice(b"12:piece lengthi16384e6:pieces");
    out.extend_from_slice(format!("{pieces}:").as_bytes());
    out.extend(std::iter::repeat_n(0u8, pieces));
    out.push(b'e');
    out
}

fn far() -> Instant {
    Instant::now() + Duration::from_secs(15)
}

/// Waits for `f` to hold, for at most ten seconds.
fn eventually(mut f: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if f() {
            return true;
        }
        thread::yield_now();
    }
    f()
}

#[test]
fn room_is_never_overdrawn_and_more_than_the_pool_is_oversize() {
    let pool = Pool::new(1000);
    let a = pool.take(600, far()).unwrap();
    // The second can't fit beside the first: it waits, then is refused.
    let soon = Instant::now() + Duration::from_millis(20);
    assert_eq!(pool.take(600, soon).unwrap_err(), Refused::Busy);
    let b = pool.take(400, far()).unwrap();
    assert_eq!(pool.used(), 1000);
    drop(a);
    assert_eq!(pool.used(), 400);
    assert_eq!(pool.take(1001, far()).unwrap_err(), Refused::Oversize);
    drop(b);
    assert_eq!((pool.used(), pool.peak()), (0, 1000));
}

#[test]
fn a_waiting_reserve_takes_room_as_it_comes_free() {
    let pool = Pool::new(100);
    let held = pool.take(80, far()).unwrap();
    let (tx, rx) = mpsc::channel();
    let p = pool.clone();
    let waiter = thread::spawn(move || {
        let r = p.take(50, far());
        tx.send(()).unwrap();
        r.map(|r| r.bytes())
    });
    assert!(rx.recv_timeout(Duration::from_millis(50)).is_err());
    drop(held);
    assert_eq!(waiter.join().unwrap(), Ok(50));
    assert_eq!(pool.used(), 0);
}

proptest! {
    #![proptest_config(ProptestConfig::with_cases(16))]

    /// However reserves of any size overlap across threads, what's held
    /// never passes the pool, and all of it comes back.
    #[test]
    fn concurrent_reserves_stay_within_the_pool(
        sizes in prop::collection::vec(
            prop::collection::vec(1usize..=1000, 1..20),
            2..8,
        )
    ) {
        let pool = Pool::new(1000);
        let threads: Vec<_> = sizes
            .into_iter()
            .map(|sizes| {
                let pool = pool.clone();
                thread::spawn(move || {
                    for n in sizes {
                        let r = pool.take(n, far()).unwrap();
                        assert!(pool.used() <= pool.capacity());
                        thread::yield_now();
                        drop(r);
                    }
                })
            })
            .collect();
        for t in threads {
            t.join().unwrap();
        }
        prop_assert!(pool.peak() <= 1000);
        prop_assert_eq!(pool.used(), 0);
    }
}

/// Reserves are served in the order they ask: a whole-pool reserve
/// waiting behind small ones isn't overtaken by small ones that ask after
/// it, however many keep coming.
#[test]
fn a_large_reserve_isnt_starved_by_small_ones() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let pool = Pool::new(100);
    let stop = Arc::new(AtomicBool::new(false));
    let small: Vec<_> = (0..8)
        .map(|_| {
            let (pool, stop) = (pool.clone(), stop.clone());
            thread::spawn(move || {
                while !stop.load(Ordering::Relaxed) {
                    if let Ok(r) = pool.take(20, far()) {
                        thread::yield_now();
                        drop(r);
                    }
                }
            })
        })
        .collect();
    assert!(eventually(|| pool.used() > 0), "the small ones are running");
    let whole = pool.take(100, Instant::now() + Duration::from_secs(15));
    assert_eq!(whole.as_ref().map(Reserved::bytes), Ok(100));
    drop(whole);
    stop.store(true, Ordering::Relaxed);
    for t in small {
        t.join().unwrap();
    }
    assert_eq!(pool.used(), 0);
}

#[test]
fn the_room_comes_back_after_an_error_and_a_panic() {
    let parses = Parses::main(16 << 20);
    assert_eq!(parses.info(b"d4:name").unwrap_err(), Refused::Invalid);
    assert_eq!(parses.pool().used(), 0);

    let p = parses.clone();
    let raw = dict(3, 2, 4, 8, 20);
    let panicked = thread::spawn(move || {
        let (_info, held) = p.info(&raw).unwrap();
        assert!(held.bytes() > 0);
        panic!("mid-parse");
    })
    .join();
    assert!(panicked.is_err());
    assert_eq!(parses.pool().used(), 0);
}

/// A task waiting on a parse can be cancelled: the parse's own thread keeps
/// its room until it ends, then gives it back.
#[tokio::test]
async fn a_cancelled_parse_keeps_its_room_until_it_ends() {
    let parses = Parses::main(16 << 20);
    let raw = dict(3, 2, 4, 8, 20);
    let (go, wait) = mpsc::channel::<()>();
    let (started, on_start) = mpsc::channel::<()>();
    let p = parses.clone();
    let task = tokio::spawn(async move {
        tokio::task::spawn_blocking(move || {
            let held = p.info(&raw).map(|(_, held)| held);
            started.send(()).unwrap();
            wait.recv().ok();
            drop(held);
        })
        .await
    });
    tokio::task::spawn_blocking(move || on_start.recv_timeout(Duration::from_secs(10)))
        .await
        .unwrap()
        .unwrap();
    task.abort();
    assert!(task.await.unwrap_err().is_cancelled());
    assert!(parses.pool().used() > 0, "still parsing: still held");
    go.send(()).unwrap();
    let pool = parses.pool().clone();
    let back = tokio::task::spawn_blocking(move || eventually(|| pool.used() == 0))
        .await
        .unwrap();
    assert!(back);
}

#[test]
fn a_parse_that_cant_get_room_in_time_is_busy_never_unreserved() {
    let parses = Parses::main(16 << 20).with_wait(Duration::from_millis(30));
    let whole = parses.pool().take(parses.pool().capacity(), far()).unwrap();
    assert_eq!(
        parses.info(&dict(1, 1, 1, 4, 20)).unwrap_err(),
        Refused::Busy
    );
    drop(whole);
    assert!(parses.info(&dict(1, 1, 1, 4, 20)).is_ok());
}

/// Refused for its size: bytes, decode memory, files or items. Refused as
/// invalid: anything else, name and path lengths included.
#[test]
fn size_refusals_are_oversize_and_the_rest_invalid() {
    let parses = Parses::main(16 << 20);
    let base = *parses.limits();
    let ok = dict(4, 2, 3, 8, 20);
    assert!(parses.info_with(&ok, &base).is_ok());
    let cases = [
        (
            Limits {
                max_info_bytes: ok.len() - 1,
                ..base
            },
            Refused::Oversize,
        ),
        (
            Limits {
                max_files: 3,
                ..base
            },
            Refused::Oversize,
        ),
        (
            Limits {
                max_items: 10,
                ..base
            },
            Refused::Oversize,
        ),
        (
            Limits {
                max_decoded_bytes: 64,
                ..base
            },
            Refused::Oversize,
        ),
        (
            Limits {
                max_name_bytes: 7,
                ..base
            },
            Refused::Invalid,
        ),
        (
            Limits {
                max_path_bytes: 5,
                ..base
            },
            Refused::Invalid,
        ),
        (
            Limits {
                max_path_depth: 2,
                ..base
            },
            Refused::Invalid,
        ),
    ];
    for (limits, want) in cases {
        assert_eq!(
            parses.info_with(&ok, &limits).unwrap_err(),
            want,
            "{limits:?}"
        );
        assert_eq!(parses.pool().used(), 0);
    }
    assert_eq!(parses.info(b"le").unwrap_err(), Refused::Invalid);
}

/// A pool too small for a dict's per-byte budget still parses it when its
/// decode really fits; only a decode that needs more is refused, as
/// oversize.
#[test]
fn a_small_pool_refuses_only_what_really_needs_more() {
    let room = 4 << 20;
    let parses = Parses::within(16 << 20, room);
    // Mostly piece hashes: a large per-byte budget, a tiny tree.
    let hashes = dict(2, 1, 4, 8, 20 * 100_000);
    assert!(reserve(&Limits::DEFAULT, hashes.len()) > room);
    let (_info, held) = parses.info(&hashes).unwrap();
    assert!(held.bytes() <= room);
    drop(held);
    // Many files: a tree that doesn't fit the room.
    let files = dict(20_000, 4, 1, 8, 20);
    assert_eq!(parses.info(&files).unwrap_err(), Refused::Oversize);
    assert!(Parses::main(16 << 20).info(&files).is_ok());
    assert_eq!(parses.pool().used(), 0);
}

#[test]
fn the_main_pool_holds_its_largest_parse_and_stored_limits_hold_every_node() {
    let parses = Parses::main(47 << 20);
    let largest = reserve(parses.limits(), 47 << 20);
    assert_eq!(parses.pool().capacity(), largest.max(main_floor()));
    assert!(parses.reserve_for(&STORED_LIMITS, 64 << 20).is_ok());
    let worker = Parses::worker(3 << 20);
    assert!(reserve(worker.limits(), 3 << 20) <= WORKER_ROOM);
}

/// Whatever the fetch bound, the main pool holds the largest dict a
/// source may hand over under the default limits.
#[test]
fn a_small_fetch_bound_still_holds_a_default_sized_dict() {
    let parses = Parses::main(1 << 20);
    assert_eq!(parses.limits().max_info_bytes, 1 << 20);
    assert!(
        parses
            .reserve_for(&Limits::DEFAULT, Limits::DEFAULT.max_info_bytes)
            .is_ok()
    );
}

/// A reserve whose caller has gone leaves the line within a few polls,
/// long before its deadline, and the count comes back to where it was.
#[test]
fn a_reserve_gives_up_its_place_once_told_to() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let pool = Pool::new(100);
    let held = pool.take(100, far()).unwrap();
    let go = Arc::new(AtomicBool::new(true));
    let (p, g) = (pool.clone(), go.clone());
    let started = Instant::now();
    let waiter = thread::spawn(move || {
        p.take_while(50, Instant::now() + Duration::from_secs(60), &|| {
            g.load(Ordering::Relaxed)
        })
        .map(|r| r.bytes())
    });
    assert!(eventually(|| pool.waiting() == 1), "the reserve waits");
    go.store(false, Ordering::Relaxed);
    assert_eq!(waiter.join().unwrap(), Err(Refused::Busy));
    assert!(started.elapsed() < Duration::from_secs(30), "gave up early");
    assert_eq!((pool.waiting(), pool.used()), (0, 100));
    drop(held);
    assert_eq!((pool.waiting(), pool.used()), (0, 0));
}

/// A reserve that may give up keeps its place in line while it waits:
/// a smaller one asking after it isn't served first, and once it has its
/// room the count is exact.
#[test]
fn a_reserve_that_may_give_up_keeps_its_place() {
    let pool = Pool::new(100);
    let held = pool.take(60, far()).unwrap();
    let p = pool.clone();
    let first = thread::spawn(move || p.take_while(80, far(), &|| true).map(|r| r.bytes()));
    assert!(eventually(|| pool.waiting() == 1), "the first waits");
    let p = pool.clone();
    let (tx, rx) = mpsc::channel();
    let second = thread::spawn(move || {
        let r = p.take(30, far());
        tx.send(()).unwrap();
        r.map(|r| r.bytes())
    });
    assert!(eventually(|| pool.waiting() == 2), "the second waits");
    // 30 fits beside the 60 held, but the first is ahead of it.
    assert!(rx.recv_timeout(Duration::from_millis(200)).is_err());
    assert_eq!(pool.used(), 60);
    drop(held);
    assert_eq!(first.join().unwrap(), Ok(80));
    assert_eq!(second.join().unwrap(), Ok(30));
    assert_eq!((pool.waiting(), pool.used()), (0, 0));
}

/// When the head of the line gives up, the reserve behind it that fits
/// gets its room at once, not at its own deadline.
#[test]
fn a_reserve_behind_one_that_gives_up_is_served_promptly() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let pool = Pool::new(100);
    let held = pool.take(60, far()).unwrap();
    let go = Arc::new(AtomicBool::new(true));
    let (p, g) = (pool.clone(), go.clone());
    let head = thread::spawn(move || {
        p.take_while(80, far(), &|| g.load(Ordering::Relaxed))
            .map(|r| r.bytes())
    });
    assert!(eventually(|| pool.waiting() == 1), "the head waits");
    let p = pool.clone();
    let behind = thread::spawn(move || {
        // A plain take: it's woken only by the pool, never polled.
        let deadline = Instant::now() + Duration::from_secs(60);
        let r = p.take(30, deadline);
        (r.map(|r| r.bytes()), Instant::now())
    });
    assert!(eventually(|| pool.waiting() == 2), "the second waits");
    let gave_up = Instant::now();
    go.store(false, Ordering::Relaxed);
    assert_eq!(head.join().unwrap(), Err(Refused::Busy));
    let (got, at) = behind.join().unwrap();
    assert_eq!(got, Ok(30));
    assert!(
        at.duration_since(gave_up) < Duration::from_secs(10),
        "served {:?} after the head gave up",
        at.duration_since(gave_up)
    );
    assert_eq!((pool.waiting(), pool.used()), (0, 60));
    drop(held);
    assert_eq!(pool.used(), 0);
}

/// A reserve that may give up still gives up at its deadline, waking the
/// one behind it, and the count comes back to where it was.
#[test]
fn a_reserve_that_may_give_up_is_busy_at_its_deadline() {
    let pool = Pool::new(100);
    let held = pool.take(60, far()).unwrap();
    let p = pool.clone();
    // Long enough for the second to queue behind it on a slow runner.
    let soon = Instant::now() + Duration::from_secs(10);
    let head = thread::spawn(move || p.take_while(80, soon, &|| true).map(|r| r.bytes()));
    assert!(eventually(|| pool.waiting() == 1), "the head waits");
    let p = pool.clone();
    let behind = thread::spawn(move || {
        p.take(30, Instant::now() + Duration::from_secs(60))
            .map(|r| r.bytes())
    });
    assert!(
        eventually(|| pool.waiting() == 2),
        "the second queues behind"
    );
    assert_eq!(head.join().unwrap(), Err(Refused::Busy));
    // Woken by the head leaving, long before its own 60 s.
    assert!(eventually(|| behind.is_finished()), "the second is served");
    assert_eq!(behind.join().unwrap(), Ok(30));
    assert_eq!((pool.waiting(), pool.used()), (0, 60));
    drop(held);
    assert_eq!(pool.used(), 0);
}

/// A `go_on` that panics takes its reserve out of the line: the pool
/// isn't wedged behind a ticket nobody holds, and the one behind it is
/// served at once.
#[test]
fn a_panicking_go_on_leaves_the_line() {
    let pool = Pool::new(100);
    let held = pool.take(60, far()).unwrap();
    let boom = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let (p, b) = (pool.clone(), boom.clone());
    let head = thread::spawn(move || {
        let _ = p.take_while(80, far(), &|| {
            assert!(
                !b.load(std::sync::atomic::Ordering::Relaxed),
                "go_on panicked"
            );
            true
        });
    });
    assert!(eventually(|| pool.waiting() == 1), "the head waits");
    let p = pool.clone();
    let behind = thread::spawn(move || {
        p.take(30, Instant::now() + Duration::from_secs(60))
            .map(|r| r.bytes())
    });
    assert!(
        eventually(|| pool.waiting() == 2),
        "the second queues behind"
    );
    boom.store(true, std::sync::atomic::Ordering::Relaxed);
    assert!(head.join().is_err(), "the panic reaches the caller");
    assert!(eventually(|| behind.is_finished()), "the second is served");
    assert_eq!(behind.join().unwrap(), Ok(30));
    assert_eq!((pool.waiting(), pool.used()), (0, 60));
    drop(held);
    assert_eq!(pool.used(), 0);
}
