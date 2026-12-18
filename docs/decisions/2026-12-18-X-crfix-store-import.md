# X-crfix-store-import decisions

Fixes two code-review findings on imports, IMP-01 and IMP-03 (`docs/security/v1/3-sources.md`). Neither is held. They refine `2026-10-30-IMP-1.md` and `2026-10-31-IMP-4.md` and loosen no owner decision.

## IMP-01: verified metadata upgrades every unverified import
- **The rule:**
  - A verified info dict committed over a stored import now replaces the import's name, files, piece data and quality, and fills a missing v2 hash (a stored one is kept), when the stored row is `FILES_PARTIAL`, as before, or when it's `IMPORTED` and its quality (`import::quality`) isn't `verified`: unknown, unverified or conflicting.
  - Before, `upgrade_partial` returned at once for any row without `FILES_PARTIAL`. So an import whose files add up to its size kept `unverified` for good, whatever verified dict arrived later.
  - The function is now `upgrade_unverified` (`crates/store/src/lib.rs`).
- **Nothing else about the upgrade changes.** Both kinds of row go through the same code after the check:
  - the flag merge: `IMPORTED` and `BACKFILL` kept, `PRIVATE_SOURCE` only if both sides have it;
  - sticky-private (IMP-1): a private import stays private, and a private dict makes a public import private;
  - the enrichment rewrite, and the class-correction re-mark;
  - the quality row written as verified and complete (`import::verified_upgrade`);
  - the `reindex_log` entry, so the index reads the row again.
- **The new name and files are what's judged.** Every path that delivers a verified dict judges that dict before the commit: the writer's verdict, and `judge_sealed` for a cache file, an upload and the watch folder. The upgrade writes the row's flags from the dict and that verdict's marks. So a mark the imported text earned, such as `HIDDEN` or `DEMOTED`, doesn't carry over.
- **Which paths reach it.**
  - Everything verified goes through `commit_one`: a crawler BEP 9 fetch, the start-time refetch, a torrent-cache file, an upload, the watch folder and a remote worker's prepared row.
  - **A remote worker's record still upgrades only a partial import** (`2026-11-07-WK-9.md`: a remote record never rewrites a complete row it matches). The wider rule applies only to a dict verified on this node (`locally_verified`). Otherwise a worker's word would mark a complete import verified, and that quality would then keep a real local upgrade out.
  - Promoting an unverified item onto a stored row (`unverified.rs`) also goes through it, so it upgrades in the same cases.
  - A dict that isn't verified (`verified: false`) never upgrades.
- **Today the upgrade fires on an upload, the watch folder and a have-filter race.** The crawler never fetches a hash it already stores. The start-time refetch and the torrent cache only ask for partial imports. So most complete-but-unverified imports aren't offered a verified dict yet. The runner has queued the wider delivery as `X-import-verify-refetch`.
- **Cost on the crawler's path: none for network rows.** The flags read was already there. The quality read (two primary-key lookups) runs only when the stored row is `IMPORTED` and not partial. The crawler reaches a stored row only through a have-filter race.

## IMP-03: interrupted import jobs are recorded at start
- **The rule:** `Store::interrupt_import_jobs` now runs every time something opens the store that proves no import is running:
  - **The server**, on its control connection's open (`crates/lodestar/src/services.rs`, beside `remove_stale_copies`), before the HTTP bind. The settings registry's earlier open is left alone (runner).
  - **The CLI's writing verbs** (`start`, `resume`, `pause`, `cancel`, `remove`, and the old `import-bitmagnet`), inside `open_exclusive` once the store is held exclusively, before the verb acts. The read-only verbs (`inspect`, `status`) open a reader and never call it.
- **Why it's safe:**
  - An import holds the store with `locking_mode=EXCLUSIVE` for its whole run, so neither of these opens can succeed beside one.
  - The server drives no import: it touches import jobs only to complete indexing ones, which the call leaves alone.
  - So a job still marked as reading has no process left.
- **What changes:**
  - `resume` of a job whose process died now always goes through `resume_import_job`'s revalidation: source identity, credential and room for the whole rest of the source. Before, it skipped that and only checked one batch at a time.
  - `status` names the job's reason as interrupted.
- **`status` stays read-only (runner).** When it reads the store without contention, it shows a job still marked as running and reading as `blocked: interrupted`, with a note that this isn't recorded yet, and writes nothing. `--json` gives the same view, with `"recorded": false` on such a job and `true` on the rest. When an import holds the store, `status` shows that import's live progress, or the refusal, as before.

## Tests
- **IMP-01:**
  - `crates/store/tests/import_verify_upgrade.rs`: unknown, unverified and conflicting complete imports upgrade; the import's marks don't carry over; sticky-private both ways; a partial import still upgrades; an already verified import and a network row are left alone; an unverified delivery never upgrades; a remote worker's record leaves a complete import alone, and a local dict still upgrades it after; a verified promotion of an unverified item onto the import upgrades it.
  - `an_upload_verifies_a_complete_unverified_import` (`crates/pipeline/tests/local_torrent.rs`) runs end to end through the writer's lease-free entry, which uploads, the watch folder and cache files share.
- **IMP-03:**
  - `a_start_records_an_import_that_died_as_interrupted` (`services.rs`).
  - `status_shows_a_killed_import_as_interrupted_and_the_next_verb_records_it` and `resume_of_a_killed_import_revalidates_it` (`cli/import/tests.rs`).
  - Each test of a new behaviour fails without its change. The guard tests (an already verified import, a network row, an unverified delivery, a remote record) pass on `main` too: they pin what must not change.
