# memh: memory while torrents are stored

Feeds synthetic torrents through the real pipeline, store and index, and prints RssAnon, live heap and committed bytes. No network. For X-serve-memory-return.

1. In `Cargo.toml`, replace `/path/to/lodestar-v2` with your worktree, and copy this folder outside the repository.
2. `cargo build --release`.
3. `MEMH_DIR=<empty folder on disk> ./target/release/memh 150 20000,130000 30`: torrents a second, stages (the feed pauses at each), idle seconds per stage. `EVERY` sets the line's step (10,000), `COMMIT_MS` and `POLL_MS` the index's commits.

Keep the feed at 150 a second or less: faster, merges pile up and the figures show that instead. One run varies a lot, so compare alternating pairs.
