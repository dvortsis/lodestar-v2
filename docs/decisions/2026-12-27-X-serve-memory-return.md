# X-serve-memory-return decisions

On Linux `serve` gives freed memory back sooner, as workers do since `2026-12-25-X-worker-memory-return.md`. The runner approved the parts below by message (2026-12-27Z and 2026-12-28Z).

- **mimalloc gives `serve`'s freed pages back after 100 ms, not after a second.** The supervisor sets `MIMALLOC_PURGE_DELAY` for the process that does the work, beside `MIMALLOC_ALLOW_THP`, so no second start is needed.
  - **Yours wins:** it isn't set when the variable, in any letter case, or mimalloc's older name for it (`MIMALLOC_RESET_DELAY`) is set already.
  - **`LODESTAR_THP=allow` doesn't change it.** That switch is about huge pages.
  - **Linux only.** Windows and macOS stay as they were.
  - **The programs Lodestar runs don't inherit it:** a companion's environment is cleared and built from a list.
- **Workers keep 10 ms.** Their memory limit was measured with it, and a worker doesn't store torrents itself. `crates/lodestar/src/allocator.rs` holds the variable's name once, and both values.
- **Which starts don't get it:** `serve --fixture`, `serve --child` run by hand, and the commands that do one job and exit.
- **After an update from inside the app it takes effect only once the image or package is updated too.** The supervisor is the installed version's code, and an older one doesn't set the variable. Until then memory behaves as before. A second start in the child would close this; it isn't worth it.
- **It makes the level lower. It isn't shown to make a slower rise.** Resident memory of the real pipeline, store and index while 150 torrents a second are stored, average from 50,000 to 130,000 torrents:

| | 1 s (before) | 100 ms | 10 ms |
|---|---:|---:|---:|
| Anonymous memory | 187 MiB | 118 MiB | 104 MiB |
| Runs | 5 | 2 | 5 |
| Rise per 1,000 torrents, each run (MiB) | 0.11, 0.14, 0.21, 0.50, 0.11 | 0.14, 0.09 | 0.08, 0.20, 0.22, 0.08, 0.09 |
| Storing as fast as possible, median of five rounds taking turns | 3,216/s | 3,127/s | 2,883/s |

  - One pair to 200,000 torrents: 190 MiB at 1 s, 106 MiB at 10 ms.
  - One pair fed 15 a second with an index commit every 4 torrents, 30,000 to 75,000: 179 MiB at 1 s, 77 MiB at 10 ms. The whole run took 8% more CPU.
- **100 ms, not 10,** because of the cost: at 10 ms storing as fast as possible was 9% and 10% slower in two sets of five rounds, over the 5% the runner allows. At 100 ms it's 2.8% slower.
- **Search is no slower overall at 10 ms.** Over all query classes of `search-bench` at 200,000 torrents (five pairs), p50 and p95 are within 1%. Facets and suggestions read about 4% slower at p95 and other classes faster, within the spread between runs. Searches while torrents are stored (three pairs) show no slowdown either.
  - **Not measured:** search at 100 ms, which gives memory back less often, and how soon a new torrent is searchable. `search-bench` stopped at that last part in both arms, because a corpus it has used before already holds the torrents it adds there.
- **How it was measured:** 2026-12-27Z and 2026-12-28Z, four cores, static musl builds with mimalloc for Rust and C as releases have it, transparent huge pages off. `search-bench` and `ingest-bench` use the system's allocator, so they were built with mimalloc for this. The committed ones are unchanged. The harness is `tools/memh` on the `runner-state` branch.
