# X-hot-columns-count decisions

The startup line `app.hot_columns` now reports how many torrents the swarm-stats columns hold, which on a rebuild is exactly the number stored.

- **Cause.** The line logged `HotColumns::len`, which is one past the highest torrent id written (`crates/store/src/hot.rs`), not a count. Torrent ids start at 1, so 200,000 stored logged `torrents=200001` (X-test-vm, 5 of 5 starts), and any gap in the ids inflates it further: unverified items draw from the same id sequence, and deleted torrents leave their ids behind.
- **The count is the ids with a last-seen value** (`HotColumns::torrents`). Every stored torrent gets one: from SQLite when the columns are rebuilt, and on insert as the pipeline runs. Swarm values alone don't count, since a scrape result never creates a torrent. It's an in-memory scan up to the id bound, so no SQL count (a full table scan) is added to startup.
- **`lodestar_hot_columns_ids` keeps reporting the id bound.** Its help text already says "one past the highest torrent id", which is what it measures (`docs/decisions/2026-10-22-M4.md`), so it doesn't change.
- **Known limit, unchanged here:** nothing clears a deleted torrent's hot values while the server runs, so a snapshot saved after a delete counts that id until the next rebuild from SQLite.
- **Tests.** A unit test counts ids with a gap, an id in a later chunk and swarm values without a last-seen value, before and after a snapshot round trip. `crates/pipeline/tests/hot_count.rs` stores exactly five torrents and checks the count through `open_hot` on the rebuild path and the snapshot path. No test reads the log line itself, a one-line call site.
