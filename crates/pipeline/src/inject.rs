//! Panics a test injects into the code it tests, by the key of the torrent
//! that code works on. By key, not by thread: the writer judges and writes
//! on the blocking pool's threads.
//!
//! The tests run at once in one process, so a panic armed on a key two of
//! them have would hit both. Only a key made here ([`own_key`],
//! [`own_info`]) can be armed, each is made once, and an injection goes with
//! its [`Injected`].

use std::collections::BTreeSet;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};

use lodestar_bencode::{OwnedValue, decode, to_vec};
use lodestar_metainfo::{Info, InfoHash};

/// Where a panic is injected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum At {
    /// Judging a torrent or a file.
    Judging,
    /// Judging a torrent with a correction, beside what `read_with` catches.
    Correcting,
    /// Working out a hold's payload signature.
    Signing,
}

struct Armed {
    id: u64,
    at: At,
    key: InfoHash,
    /// How many hits pass before the only one that panics; `None` when each
    /// one panics.
    passes: Option<usize>,
}

static NEXT: AtomicU64 = AtomicU64::new(1);
static OWN: Mutex<BTreeSet<InfoHash>> = Mutex::new(BTreeSet::new());
static ARMED: Mutex<Vec<Armed>> = Mutex::new(Vec::new());

fn locked<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Bytes no other call gives.
fn unique() -> [u8; 20] {
    let mut bytes = [0xee; 20];
    bytes[12..].copy_from_slice(&NEXT.fetch_add(1, Ordering::Relaxed).to_be_bytes());
    bytes
}

/// A key no other test has.
pub(crate) fn own_key() -> InfoHash {
    let key = InfoHash(unique());
    locked(&OWN).insert(key);
    key
}

/// The v1 info dict `raw` with pieces of its own: the same torrent to every
/// rule, under a hash no other test has.
pub(crate) fn own_info(raw: &[u8]) -> Vec<u8> {
    let OwnedValue::Dict(mut info) = decode(raw).unwrap().to_owned_value() else {
        panic!("not a dictionary");
    };
    let pieces = info.insert(b"pieces".to_vec(), OwnedValue::Bytes(unique().to_vec()));
    assert!(matches!(pieces, Some(OwnedValue::Bytes(p)) if p.len() == 20));
    let raw = to_vec(&OwnedValue::Dict(info));
    locked(&OWN).insert(Info::parse(&raw).unwrap().primary_hash());
    raw
}

/// An injection in force until it's dropped.
#[must_use]
pub(crate) struct Injected(u64);

impl Drop for Injected {
    fn drop(&mut self) {
        locked(&ARMED).retain(|a| a.id != self.0);
    }
}

fn arm(at: At, key: InfoHash, passes: Option<usize>) -> Injected {
    assert!(
        locked(&OWN).contains(&key),
        "a panic armed on a key other tests can have: take one from inject::own_key or own_info"
    );
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    locked(&ARMED).push(Armed {
        id,
        at,
        key,
        passes,
    });
    Injected(id)
}

/// Every hit of `at` for `key` panics.
pub(crate) fn always(at: At, key: InfoHash) -> Injected {
    arm(at, key, None)
}

/// One hit of `at` for `key` panics, after `passes` that don't.
pub(crate) fn once(at: At, key: InfoHash, passes: usize) -> Injected {
    arm(at, key, Some(passes))
}

/// The code under test is at `at` with `key`.
pub(crate) fn hit(at: At, key: InfoHash) {
    let panics = {
        let mut armed = locked(&ARMED);
        match armed.iter().position(|a| a.at == at && a.key == key) {
            None => false,
            Some(i) => match &mut armed[i].passes {
                None => true,
                Some(0) => {
                    armed.remove(i);
                    true
                }
                Some(n) => {
                    *n -= 1;
                    false
                }
            },
        }
    };
    assert!(!panics, "injected");
}

mod tests {
    use super::*;

    fn panics(at: At, key: InfoHash) -> bool {
        // On another thread, as the blocking pool's are.
        std::thread::spawn(move || hit(at, key)).join().is_err()
    }

    /// A v1 info dict as any test may write it.
    fn shared() -> Vec<u8> {
        let mut raw = b"d6:lengthi9e4:name1:a12:piece lengthi16384e6:pieces20:".to_vec();
        raw.extend([0; 20]);
        raw.push(b'e');
        raw
    }

    #[test]
    fn an_injection_hits_its_key_and_place_on_any_thread_until_dropped() {
        let (key, other) = (own_key(), own_key());
        let armed = always(At::Judging, key);
        assert!(panics(At::Judging, key) && panics(At::Judging, key));
        assert!(!panics(At::Signing, key) && !panics(At::Correcting, key));
        assert!(!panics(At::Judging, other));
        drop(armed);
        assert!(!panics(At::Judging, key));
    }

    #[test]
    fn one_injected_once_panics_after_its_passes() {
        let key = own_key();
        let _armed = once(At::Judging, key, 2);
        let hits = [(); 5].map(|()| panics(At::Judging, key));
        assert_eq!(hits, [false, false, true, false, false]);
        // Dropped before it panicked, it never does.
        drop(once(At::Judging, key, 0));
        assert!(!panics(At::Judging, key));
    }

    /// Every torrent made here has its own hash, and differs in its pieces
    /// alone.
    #[test]
    fn a_torrent_of_its_own_differs_in_its_pieces_alone() {
        let raw = shared();
        let own = [own_info(&raw), own_info(&raw)];
        let hashes: BTreeSet<_> = [&raw, &own[0], &own[1]]
            .map(|r| Info::parse(r).unwrap().primary_hash())
            .into();
        assert_eq!(hashes.len(), 3);
        let pieces = raw.len() - 21;
        for own in own {
            assert_eq!(own.len(), raw.len());
            assert_eq!(own[..pieces], raw[..pieces]);
        }
    }

    /// A panic can't be armed on a hash another test can have too: the test
    /// that tries fails each time, not the other one now and then.
    #[test]
    #[should_panic(expected = "a key other tests can have")]
    fn a_shared_key_cannot_be_armed() {
        let _armed = always(
            At::Correcting,
            Info::parse(&shared()).unwrap().primary_hash(),
        );
    }
}
