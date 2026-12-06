# runner-records-r40 decisions

The runner's records from the slices that landed or reached step 0 on 2026-12-04 after r39, through 22:30Z. The calls below are the runner's under `docs/owner-decisions.md` §2.19 and §2.26 and are flagged to the owner (the dashboard's "Runner calls flagged to you (2026-12-04, records r40)" note). No owner decision or owner-set number changes.

## New slices

- **X-crfix-search-api's title drops SEARCH-05**, which moves to part 2.
- **X-crfix-search-api-r2 (Opus, core) gates the 1.0 cut** and joins G-v1-security's dependencies, as part 1 is there. SEARCH-05, a time budget and a concurrency cap for `/search` (Torznab included), split from X-crfix-search-api so each PR stays reviewable (#1291 is part 1). X-crfix-search-index and X-crfix-api-keys, which share `crates/search/**` and `crates/api/src/search.rs`, now wait for it.
- **X-logscrub-fix-4 (Opus, core) gates the 1.0 cut** and joins G-v1-security's dependencies. It is the follow-up from X-logscrub-fix-3's reviews (important, log redaction); the detail is held (`docs/security/v1/README.md` §5) and goes to the session by message.
- **X-crfix-companions-r2 and X-crfix-companions-r3 (Opus, core) gate the 1.0 cut** and join G-v1-security's dependencies, beside X-crfix-companions. They are parts 2 (CMP-02) and 3 (CMP-05) of the companions code-review fixes; part 1 (CMP-03 and CMP-04, #1286) merged under X-crfix-companions, whose title now names its own findings. Each part gets its own id so the gates count it.
- **X-companions-followups (Opus, core) is fill work.** The known limits X-crfix-companions part 1 recorded (#1286): the route editor's Direct note for a companion that has no interface value says what Direct does once the API reports it; a way to clear the kept folder rows of template-only companions and the companion-files row; and the template form remembering Lodestar's data folder. Today's behaviour only refuses more, never less. It runs after X-crfix-companions-r3, which shares its owns.

## Owns

- **X-sec-cr-wire-b** gains `crates/metainfo/**`, granted at its step 0.

## Flags for the owner (§2.19, §2.26)

- **The watch folder keeps at most 100,000 imported files** (X-filter03-leftovers-3). Past that, new files are deleted after import, as delete mode does, with a log line when the list is full. The kept copies are checked again in rotating batches (4,096 per poll when the store changed, 256 otherwise, and all of them at start-up), so a full pass of 100,000 takes up to about 65 minutes while nothing changes.
- **Two web size limits rise; the first view is unchanged.**
  - The Settings companions parts go from 29.5 to 29.75 KB (X-crfix-companions part 1: the template form's field for Lodestar's host data folder).
  - The on-demand "Settings logging event names, sources" goes from 768 B to 1,280 B (X-filter03-leftovers-3: two new watch-folder log events, measured 926 B, plus the file's own headroom rule).
- **Search gets a time budget of 10 s and at most 8 searches at once** (X-crfix-search-api-r2, the runner's step-0 call for SEARCH-05).
- **The contract docs gain `matched_file_count`** (X-crfix-search-api part 1): a row in `docs/metrics.md` §7.1 and a sentence in `docs/architecture.md` §8, describing the new field.
- **X-sec-cr-wire-b:** the runner made calls within its held detail, flagged by id. The runner gives the owner the specifics directly.
- **Unchanged from r37:** X-win-upd-manual-rollback-2 stays a 1.0 limit if it isn't merged at the cut.
