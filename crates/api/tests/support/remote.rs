//! Shared by this crate's privacy-gate tests, which include it by path.
//! Since X-wk12-rail-full the store refuses a `REMOTE_UNVERIFIED` row
//! written without its remote worker (imports never carry the bit), so a
//! test that only needs a remote-flagged row for a gate writes an ordinary
//! row and sets the bit here, as a v0.5.2 store or a remote record would
//! hold it. Test-only: never part of a production API.
//! Kept identical to crates/{pipeline,store}/tests/support/remote.rs and to the
//! copy in crates/sources-plugins/tests/support/harness.rs.
#![allow(dead_code)]

use lodestar_store::{Store, flags};

/// Sets `REMOTE_UNVERIFIED` on stored torrent `id`, with SQL.
pub fn mark_remote_unverified(store: &Store, id: i64) {
    let changed = store
        .connection()
        .execute(
            "UPDATE torrents SET flags = flags | ?2 WHERE id = ?1",
            [id, flags::REMOTE_UNVERIFIED],
        )
        .unwrap();
    assert_eq!(changed, 1, "torrent {id} is stored");
}
