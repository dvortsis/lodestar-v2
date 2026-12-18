# X-import-verify-refetch: imported-unverified torrents get their verified metadata

Runner brief, 2026-12-18. Opus, core (crawler/fetch pipeline, torrent cache, store). Slot 1, the same session as X-crfix-store-import (#1559, merged). Follow-up the runner queued at that slice's step 0.

## Why
#1559 lets a verified info dict upgrade a complete-but-unverified import. Nothing yet asks for one:
- the crawler skips infohashes already stored (the local skip and the cluster workers' have-filter, `crates/lodestar/src/cluster/have.rs`);
- the torrent cache withholds a stored, complete torrent (`Withheld::Complete`, `crates/pipeline/src/torrent_cache.rs`).

So a 10M–50M import stays unverified unless someone uploads the `.torrent` by hand. The owner's 50M import is under way on testerbox. This slice makes the crawler and the cache treat an imported-unverified row as wanted, at a bounded rate.

## Scope
1. **Wanted set.** Treat stored rows that are imported and not `verified` as "known, but its metadata is wanted":
   - the local crawler's skip;
   - the cluster have-filter (keep the filter's size and its false-positive contract; say how you separate "stored" from "stored and wanted");
   - the torrent cache's `Withheld::Complete`.
   A verified commit (#1559's path) takes the row out of the set.
2. **Rate.** A 50M import must not turn the crawler into a re-fetch queue that starves new discoveries. Propose a share or budget in step 0, for example a cap on the share of metadata fetch slots that go to wanted-but-stored hashes, with a setting only if one is needed. Give a number for 10M and 50M rows. This is a performance call the runner makes (§2.26); no owner question.
3. **Remote partial upgrade.** After a remote worker's partial upgrade, quality reads Verified while the row keeps `REMOTE_UNVERIFIED` (WK-9/WK-13, on main before #1559). A later locally verified dict then can't upgrade it, and the reverify path (`crates/pipeline/src/reverify.rs`) may or may not reach it. In step 0, find whether that row is ever re-verified today, and fix it in this slice if the fix is small and in owned files; otherwise report it and the runner decides.
4. **Metrics/status:** a counter for wanted-set fetches and upgrades, in `docs/metrics.md` in the same PR. Import `status` may show how many imported rows are still unverified, if that's cheap (a counter, not a scan).

## Slice
- **Branch:** `slice/X-import-verify-refetch`. **PR title:** `X-import-verify-refetch: <title>`.
- **Owns:** name the exact files in step 0. Expected: the crawler's stored-skip, `crates/lodestar/src/cluster/have.rs`, `crates/pipeline/src/torrent_cache.rs`, `crates/pipeline/src/reverify.rs`, the store reads they need (a new read-only helper in `crates/store`, no format change without asking), `docs/metrics.md` rows, tests, `docs/decisions/*-X-import-verify-refetch.md`. Ask the runner before editing anything else. **No on-disk format change** without a step-0 ruling.
- **Overlaps:** slot 2 (X-reindex-dedupe) is in `crates/search`; slot 3 (#1560) in `crates/api` and `crates/filter`; slot 4 (#1558) in `crates/search`. Bring `main` in only when needed.
- **Step 0:** send the runner the plan for 1–4, how the wanted set is held at 50M (memory, and whether it's an index or a scan), the rate proposal with numbers, the item-3 finding, owns, and a size estimate.
- **Tests:** a stored imported-unverified hash is fetched and upgraded through each path (local crawler, cluster worker via the have-filter, torrent cache); a verified row is not re-fetched; the rate cap holds; the item-3 case if fixed. No fixed sleeps.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, tests for every crate touched.
- **Process:** `.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push, then `ready <PR> <full sha>`. The runner merges.
