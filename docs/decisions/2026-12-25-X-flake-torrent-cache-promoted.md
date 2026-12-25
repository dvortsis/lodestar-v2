# X-flake-torrent-cache-promoted decisions (PR pending)

- **What failed:** `a_cached_file_promotes_the_item_under_its_id_with_the_caches_claims` (`crates/pipeline/tests/torrent_cache.rs`), once in a full local run: `promoted` read 0, not 1.
- **Cause: the item was already gone.** The test stores an unverified item last reported in November 2023. The running writer drops items that no source has reported for 30 days, at each flush, and this test's first flush comes 100 ms after the start. When the cache's file got there later, as on a busy machine, it was stored as a new torrent, with nothing to promote.
- **Not the order of the counters.** The writer raises `stored`, then `promoted`, and only then takes in the cache's claims, which raises `on_torrent`. The test waits for `on_torrent`, so `promoted` is there by then. With a 400 ms pause between the first two counters, the test on `main` passes. No other wait in the file reads a counter too early.
- **Fix, in the test:** the item is reported now. `an_always_adult_sources_item_stays_adult_through_a_cache` has the same fault and is fixed by the same line.
- **Shown:** with the file sent 600 ms after the start, both tests fail on `main`, the first at the assertion that failed. Both pass with the fix. The delay isn't in the repository.
- **The product is right:** the age-out is `BT_MAX_AGE`, as decided.
- **Two more tests store an old item beside a running writer:** `a_sources_view_counts_its_unverified_items` (`tests/control.rs`) and `the_writer_stores_claims_and_sweeps_at_start` (`src/writer.rs`). They were found by ageing items out at the writer's start, which fails these two and no other test of the crate. Their first flushes come after 5 s and 60 s, not 100 ms, so they aren't changed here.
