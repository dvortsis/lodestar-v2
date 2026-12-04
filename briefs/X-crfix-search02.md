# X-crfix-search02: Code review: SEARCH-02 fix (blocking, search)

Runner brief, 2026-12-04. Opus, core work. One finding from the 2026-11-13 full code review, re-checked on main on 2026-12-04 (runner records r32, #1259). It isn't held, so the detail is below. First link of the search chain (X-crfix-search-api and X-crfix-search-index follow it), so keep it small and land it fast.

- **Branch:** `slice/X-crfix-search02` from current main. **PR title:** `X-crfix-search02: Code review: SEARCH-02 fix (blocking, search)`.
- **Owns:** `crates/search/**`, `docs/decisions/*-X-crfix-search02.md`. Don't edit `runner/slices.yaml` or `runner/dashboard.yaml` (#1259 carries the entry). If a fix needs a file outside these, ask the runner first.
- **Spec:** `docs/decisions/2026-11-12-GS-0.md` (the `sig:` field and "a withheld reference looks unknown"), architecture's search sections, `runner/standards.md` §5.

## SEARCH-02 (blocking): sorted `sig:<info hash>` searches serve stale per-segment results from the browse cache
- **Where:** `crates/search/src/sorted.rs` (~66 the cache key: query key, order, k, segment id, deleted count; ~130-137; ~158-173); `crates/search/src/index.rs` ~1473-1495 (the compiled key has no part for `sig:<hash>`); `crates/search/src/compile.rs` ~1141-1186 (`SamePayload` resolves the reference torrent's signature across the whole searcher at `weight()` time); used from `crates/search/src/lease.rs` ~336-349 and `index.rs` ~1655-1662. Line numbers are from 2026-11-13; re-find them on main.
- **What:** `SegmentCache` assumes one segment's matches for a query depend only on that segment and its deletes. `sig:<40 hex>` breaks that: which documents of segment A match depends on the reference torrent, which can sit in, arrive in or leave another segment, and on whether it passes the visibility clauses. Hot columns (`@hot{epoch}`) and file clauses (`@files{generation}`) carry a key part for exactly this reason; `sig:<hash>` carries none. GS-0's decisions file argues freshness only for the lease and the generation-keyed result cache.
- **Failure scenario:** clones C1..Cn sit in old segments. Someone runs `sig:H` sorted by size before the torrent with hash H is indexed (or while it is unverified or hidden): each segment caches "0 matches". H is then indexed in a new segment (or promoted, or released). The same search sorted by size now returns only H, while its count (computed fresh) and the relevance order include every clone. It stays wrong until those segments merge or take a delete, or the 4,096-entry cache empties. The reverse (the reference deleted or hidden later) keeps listing clones, against GS-0's "a withheld reference looks unknown".
- **Suggested fix:** when `node.mentions_same_payload()`, put the resolved reference (its signature, or none) into `Compiled.key`, or the searcher generation, or bypass the segment cache for such queries. Pick the one that keeps other queries' cache hits; say why in the decisions file. Check every other clause that resolves something across the whole searcher at `weight()` time and give it the same treatment, or say there is none.
- **Tests:** `sig:<hash>` under each field sort across a commit that adds the reference; the reverse (reference deleted, hidden, or made unverified); count and listing agree in each case. Today `tests/payload_sig.rs` only uses `Sort::Relevance`.

## Step 0
Reply with your plan (which key part or bypass, any other clause with the same shape, the tests, the cache-hit cost, the size) and wait for the go.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. No fixed sleeps. Benchmarks gate budgets: run the search bench before and after if the cache key changes for ordinary queries (no CPU load tests 06:00Z–15:00Z). Message the runner `ready <PR> <full sha>`; the runner merges.
