# X-filter12-fix-b decisions (#1364)

Part 2 of 2 of the fix for FILTER-12 and S4-16 (both important, child-safety core; detail held, `docs/security/v1/README.md` §5). The runner made the scope calls at step 0 (2026-12-06Z).

## FILTER-12
- **Upgrade effects,** all in the background and resumable after a restart:
  - CORE_VERSION 7: stored torrents are judged again;
  - CLASSIFY_VERSION 5: stored classifications are derived again;
  - the search index's `payload_sig` field moves to generation 2 and is backfilled.
- **CS-8 keys stored before keep working.**
- **Some torrents' `sig:` search values change,** and saved exceptions follow the new values.
- **`crates/sources-plugins` depends on `lodestar-classify`** (runner grant): the download-clients plugin reads which files count as padding with the shared rule.
- **X-filter12-fix-c records the remaining items;** detail held.
