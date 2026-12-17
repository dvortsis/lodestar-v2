# X-delete-weight-lite: a lighter delete target for the search index

Runner brief, 2026-12-17. Opus, core (search, concurrency). Slot 4, the X-rebuild-swap-mem session continuing. Not release-blocking; it lowers the rebuild's swap and the live indexer's memory between commits.

- **Branch:** `slice/X-delete-weight-lite`, from current main (with #1537). **PR title:** `X-delete-weight-lite: <title>`.
- **Owns:** `crates/search/**`, `bench/` files that measure the search index (ask first for any other), and `docs/decisions/*-X-delete-weight-lite.md`. Ask the runner before editing anything else; the runner adds the `runner/slices.yaml` and dashboard entries.
- **Background:** `docs/decisions/2026-12-17-X-rebuild-swap-mem.md`. Each `delete_term` holds a term query's weight with a BM25 cache (about 1 KiB) until the next commit, two per `reindex_log` entry.
- **Goal:** delete by term through a query whose weight carries no scoring cache, at about 100 B a delete. It's used everywhere the index deletes: the rebuild's swap catch-up, the build's follow, and the live indexer.
  - Deleted documents must be exactly the ones the term deletes select; a property test compares the two over random indexes.
  - No change to the on-disk index format or the index version, unless step 0 shows one is needed (then ask).
  - If tantivy's API can't take a custom delete query without a fork or `unsafe`, stop at step 0 and report; the workspace forbids unsafe code.
- **Measure:** at 1M on the X-rebuild-swap-mem fixture, the swap and build peaks and the live indexer's peak between commits, both against main. Give the 10M projection.
- **Step 0:** confirm the cost on main, check the tantivy version's API, and reply with the plan, the numbers and the tests before coding.
- **Bar:** `runner/standards.md`. fmt, clippy `-D warnings`, `cargo test -p lodestar-search`; no fixed sleeps (wait on a condition, 10 s deadline or more, Windows included). If a dependency changes, check `fuzz/Cargo.lock` (CI runs it `--locked`).
- **Process:** follow `.claude/skills/steward/SKILL.md`; send `ready-local <sha>` before the first push and `ready <PR> <full sha>` when green. The runner merges.
