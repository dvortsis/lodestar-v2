# X-bench-scratch-race decisions

A flake on #1244's CI: `lodestar-bench`'s `search_bench_reports_every_row_and_leaves_the_dataset_as_built` failed when `search-bench` exited with `Directory not empty (os error 39)`. That error came from removing the scratch copy that the writing rows run on. The runner approved the plan below.

- **Cause (from the code; not reproduced).** `drop_scratch` removes the copy with `remove_dir_all` right after the bench stops its live indexers and drops the scratch `SearchIndex`. Two kinds of background work can still be writing in the copy at that moment. If one creates a file after the folder has been emptied, removing the folder fails.
  - **Title builds** (`suggest/titles.rs`). Each live commit can start one, on a detached thread. A build holds the set while it runs, so dropping the index doesn't end it. It writes runs and a new set file into the index's `titles` folder.
  - **Tantivy merges.** The live indexer's thread drops its writer without waiting for merges. tantivy 0.27's `IndexWriter::drop` only marks the segment updater dead and joins the indexing workers, so a merge already running keeps writing segment files.
- **Fix.** The cause is removed, with no retry around `remove_dir_all`.
  - **`Titles::close(timeout)`:** no build starts again, and it waits up to `timeout` for a build under way to end. A builder waiting out its interval writes nothing more and exits when it wakes. A new `building` flag marks the span that may write, including the sweep and the swap that removes the old set's file. A condition variable signals its end.
  - **The bench** closes the scratch index's titles before removing the copy. It waits up to 120 s, a bench number. If a build is still running then, the run fails with a message saying so, rather than a bare filesystem error.
  - **Merges** are a bench-only wait on the live indexer, added once #1241 (which owns `live.rs`) has merged.
- **Production stays as it is (runner, 2026-11-30).** The server's stop doesn't wait for merges, and the server doesn't call `close`. A large merge could run past Docker's stop grace and turn a clean stop into a kill. Leftover merge files are already collected at the next open, and the next start sweeps what a title build left.
- **Tests.** In `titles.rs`, a build is held at its start. `close` then reports a build under way at its timeout, and sees the build end once it's released. After that, no commit or new follow starts a build.
