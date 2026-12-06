# X-filter12-fix-b decisions

Part 2 of 2 of the fix for FILTER-12 and S4-16 (both important, child-safety core; detail held, `docs/security/v1/README.md` §5). This part covers FILTER-12; part 1 (X-filter12-fix) covered S4-16. The runner made the scope calls at step 0 (2026-12-06Z).

## FILTER-12
- **Payload exceptions apply only to complete file lists.**
- **Stored torrents are judged again** (CORE_VERSION 7).
- **The search index's `payload_sig` field is rebuilt** (generation 2), by the background backfill, which resumes after a restart.
- **CS-8 keys stored before this keep working.** Saved payload exceptions follow the new reading.
- **Stored classifications are derived again** (CLASSIFY_VERSION 5).
- **X-filter12-fix-c records the remaining items;** detail held.
- The rationale is held until disclosure (§5).
