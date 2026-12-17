# X-search-load-10m-b decisions

The four polish items from the runner's review of #1518 (X-search-load-10m). These refine two of the behaviours `2026-12-16-X-search-load-10m.md` describes; the rest of that file stands.

- **A full cache entry drops its least recently used segment, not all of them.**
  - Supersedes "past that, a new segment's documents replace the entry's others" (`MAX_SEGS`, 64).
  - Each segment's documents in an entry carry their last use. A 65th segment evicts the one read longest ago, so a clause in steady use keeps its live segments while merged-away ones go.
  - Test: `a_full_entry_drops_its_least_recently_used_segment`.
- **A compiled query's file-clause sets go when the last pass running ends.**
  - `files::Joins` counts the passes (`Compiled::pass` enters one, its guard's drop leaves it). Only the last to end drops the sets. A `release()` while a pass runs defers to the last pass's end; the lease's own release after its count runs with none.
  - Before, a pass nested in another, or one running beside it on the same lease, dropped the sets the other still read. The other then found them again from the document cache or joined again: a repeated cost, never a wrong result.
  - Tests: `nested_passes_keep_the_sets_until_the_last_ends` (`Joins`), and `a_held_pass_keeps_the_sets_until_its_guard_goes` (the guard through a lease page).
- **`shared()` is documented, not changed.** It reads a part's holders when an entry is made, so an entry may go on pinning a part the file-set cache evicts later. That's safe and bounded: the entry holds the part (no address reuse), is charged for it, and ages out of the document cache's own 8 MB (`DOC_CACHE_BYTES`) like any entry.
- **The cache-key test drops a loop that couldn't fail:** a cleared cache misses by construction. It checks that the clear leaves nothing held instead.
