# X-index-watermark-guard: start-up check of the index against the reindex log

Runner brief, 2026-12-18. Opus, core (search, store). Slot 2, following X-reindex-log-prune (#1550).

`reindex_log` is now pruned behind its readers (`docs/decisions/2026-12-18-X-reindex-log-prune.md`). An index whose committed watermark is below the oldest entry still in the log has missed entries it can no longer replay: for example an index folder restored or rolled back without the store, a build folder resumed after its record was lost, or a store restored under a newer index.

- **Branch:** `slice/X-index-watermark-guard`. **PR title:** `X-index-watermark-guard: <title>`.
- **Behaviour:**
  1. At start (the live index and any resumed build folder), compare the index's committed watermark with the oldest `reindex_log` seq. When the watermark is below it and entries in between are gone, don't serve or resume from it as if complete. Resync: re-index from the store (or discard a build folder and build afresh), logged once at Warn with a neutral event.
  2. A gauge for the reindex log's floor and for what pins it (live, rebuild, percolator queue), so a floor that stops moving shows in metrics (`docs/metrics.md`).
- **Owns:** `crates/search/src/rebuild.rs` and `crates/search/src/live*.rs` start-up paths, `crates/store/src/reindex_prune.rs`, the metric registration and `docs/metrics.md` entry, the log-event catalogue entry, tests, and `docs/decisions/*-X-index-watermark-guard.md`. Ask the runner before editing anything else.
- **Step 0:** send the runner your plan, the start-up cost at 10M and 50M, and how a resync is bounded.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched, no fixed sleeps.
- **Process:** follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push, then `ready <PR> <full sha>`. The runner merges.
