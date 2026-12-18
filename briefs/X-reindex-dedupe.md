# X-reindex-dedupe: index each torrent once per catch-up batch

Runner brief, 2026-12-18. Opus, core (search). Slot 2, following X-index-watermark-guard (#1556) in the same session.

The live indexer's catch-up (`catch_up_counted` and the replay paths in `crates/search/src/index.rs` and `live.rs`) applies `reindex_log` entries one by one. A torrent written several times in a short span (an import's commit, then its enrichment rewrite, a correction re-mark, a verified upgrade, a filter put-aside and re-judge) is re-indexed once per entry. At 10M–50M imports this multiplies the indexer's work and the time it trails the store.

- **Goal:** within a batch of log entries, index each torrent id once, from its latest stored state, and delete it once when its last entry is a removal. The watermark, the cursor and crash-resume semantics stay exactly as they are.
- **Measure first:** how many entries per distinct id a 1M import (`bench/` fixtures), then an enrichment pass, writes, and the catch-up time before and after.
- **Branch:** `slice/X-reindex-dedupe`. **PR title:** `X-reindex-dedupe: <title>`.
- **Owns:** `crates/search/src/index.rs` and `crates/search/src/live.rs` (catch-up and replay only), their tests, a bench example if needed, and `docs/decisions/*-X-reindex-dedupe.md`. Ask the runner before editing anything else.
- **Overlap:** #1558 (X-rebuild-scale-cpu) touches `rebuild.rs` and the search passes, not catch-up. Whichever merges second resolves any conflict.
- **Step 0:** send the runner the measurement, the plan, how a batch is bounded (memory for the id set at 50M), and a size estimate.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched, no fixed sleeps.
- **Process:** follow `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push, then `ready <PR> <full sha>`. The runner merges.
