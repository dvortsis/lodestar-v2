# X-total-one-rule decisions

Since X-search-one-pass a search with a page counts every match, however many. `/facets` without a search's `lease` counted for itself and still estimated above 200,000 matches, though `docs/metrics.md` §7.4 says that its `total` is the search's.

- **With `lease`, `/facets` already gave the search's number,** and that stands. The search page sends it for the rows shown, so the rail and the list agree at any size. No UI change. As before, `/search` alone takes off rows its page had to leave out (gone from the store, still in the index).
- **Without `lease`, the total comes from the facets' own pass when that visited every match** (`Facets::total`). It's exact and costs nothing: the pass counts them anyway. That covers up to 1,000,000 matches, or 300,000 when a segment holds more than 300,000 torrents.
- **Above that the pass is a sample, and the total stays an estimate, marked "≈"** (`total_approx`). An exact number would take another walk over every match. `/facets` for everything took 41 ms at 10 million torrents against a limit of 100 ms (the 10M rehearsal of 2026-12-28), and a cold browse, which is such a walk with ranking, 48 ms p95. The runner ruled out a pass that makes `/facets` slower.
- **Where that can still show,** past the sampling limit only:
  - the narrow-screen filter sheet's "Show N results" for filters picked but not applied yet. No list shows that query's count then; once they're applied, the counts run on the new search's lease;
  - counts asked again after a lease expired (10 minutes unused). They're of a newer snapshot than the rows, so the two numbers could differ even if both were exact.
- **The lease's own total isn't changed by the pass.** On a search's lease, `/facets` keeps reporting what that search counted.
- **Texts corrected:** `/search`'s `total_approx` and `exact`, `groups`, a recovery count's `total_approx` (exact up to 10,000), `docs/metrics.md`, and architecture §3 and §8. The §3 target stays the owner's minimum: exact up to 100,000. The guide and the in-app help only say that "≈" marks an estimate, which is still true.
- **Test:** `the_total_is_the_searchs_with_a_lease_and_without` (`facets/tests.rs`), over 200,000 matches with the real thresholds: a browse and a word under an always-on clause, with deleted torrents, with and without the lease, sampled and not, from the cache and not.
