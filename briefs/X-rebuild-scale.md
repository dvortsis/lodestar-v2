# X-rebuild-scale: the rebuild at 50M, memory and CPU share

Runner brief, 2026-12-18. Opus, core (search, concurrency). Slot 4. It folds two queued items together, because they share the rebuild's code: X-rebuild-mem-slope and X-rebuild-cpu-share. A 50M rebuild must fit a 4-core, 15 GiB machine and leave search usable while it runs.

- **Branch:** `slice/X-rebuild-scale`, from current main (with #1537, #1540 and #1541). **PR title:** `X-rebuild-scale: <title>`.
- **Owns:** `crates/search/**`, `bench/` files that measure the search index, and `docs/decisions/*-X-rebuild-scale.md`. Settings or wiring in `crates/lodestar` only if step 0 shows they're needed (ask first). Ask the runner before editing anything else; the runner adds the `runner/slices.yaml` and dashboard entries.
- **Background:**
  - `docs/operations/imports/pilots/rebuild-10m/README.md`, "Results (r4, 2026-12-17)", and `docs/decisions/2026-12-18-G-rebuild-10M-results.md`;
  - `docs/decisions/2026-12-17-X-rebuild-swap-mem.md` (its follow-up, the pre-replay slope of about 0.14 KB a torrent);
  - `docs/decisions/2026-12-17-X-delete-weight-lite.md`.
- **What r4 showed at 10M (4 cores, 15 GiB, SATA):**
  - build-phase RSS peak 7,762 MB: 2,938 MB anon and 5,613 MB file-backed. A linear anon slope would be about 14.7 GB at 50M, which doesn't fit;
  - serving p95 during the rebuild: keyword at 4 clients 181.6 ms (line 30), file at 1 and 4 clients 356.1 and 566.8 ms (line 150). The machine was busy 0.93–0.98 with iowait under 0.01: CPU contention;
  - idle after the swap: child anon 500 → 243 MB, while file-backed grew from 1.90 to 3.03 GB between 60 s and 600 s with nothing but the server running;
  - the old index was on disk right after the swap; whether it was deleted later wasn't measured.
- **Goals:**
  1. **Memory slope.** Measure the rebuild's anon peak at 1M, 2M and 4M (or the largest the session's disk allows) and attribute it: segments being built, merges, the follow and its re-judging, the swap catch-up, caches. Bound whatever grows with the corpus, so the anon peak at 50M projects under 4 GB. Give the projection with its method.
  2. **CPU share.** While a rebuild runs, search keeps at least one core's worth of headroom: the rebuild's indexing and merge threads are capped (for example, cores − 1, at least 1) and yield to search. The target is the §1.6 serving lines at 4 cores during a rebuild. The rebuild may run slower; report its rate at each setting.
  3. **The old index after the swap.** On an idle server it's deleted within the design's bound (no lease or query in flight, or at most an hour plus a minute). Prove it with a test that holds no lease.
  4. **File-backed growth while idle.** Find what reads the index after the swap with no queries running (likely merges or warming) and say whether it's expected. Change nothing if it's page cache the kernel can reclaim; say so with evidence.
- **Hold:** results unchanged. Deleted torrents never reappear, exact counts stay exact, and the swap and resume behaviour stays as r4 measured it. No on-disk format or index version change unless step 0 shows one is needed (then ask). No unsafe code.
- **Numbers you set** (thread caps, budgets) are the runner's call under `docs/owner-decisions.md` §2.26; list them in the decisions file for the §2.19 flag.
- **Step 0:** measure on main at 1M and 2M, attribute the anon peak, check how the rebuild's threads are set, and reply with the plan, the numbers and the tests before coding. If the slice looks bigger than about 3k changed lines, propose a split.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-search`; no fixed sleeps (wait on a condition with a deadline of at least 10 s, Windows included). If a dependency changes, check `fuzz/Cargo.lock` (CI runs it `--locked`).
- **Process:** follow `.claude/skills/steward/SKILL.md`; send `ready-local <sha>` before the first push and `ready <PR> <full sha>` when green. The runner merges.
