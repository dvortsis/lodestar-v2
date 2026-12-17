# X-rebuild-swap-mem decisions (#1537)

**Supersedes** part of architecture §16's "M5 decisions (index rebuild)" (`docs/architecture.md`, the `Serving::open_or_rebuild` bullets): that the build "builds up to a snapshot taken at the start … rather than chasing new torrents; those are added at the swap", and that "the new index catches up once more and commits" in one commit. Both changed, as below; the rest of that design (the directory name as proof, the swap order, the old index serving until the switch) stands.

The search rebuild's swap held, in memory, every delete its catch-up queued since the build's last commit. G-rebuild-10M's r3 run was killed for it at 10M (14.4 GiB anonymous memory, plus full swap). Built after the runner's ruling on r3's findings (2026-12-17); the runner sets the rebuild's memory target under `docs/owner-decisions.md` §2.26.

## What grew
- **tantivy's delete queue** (tantivy 0.27.0): `IndexWriter::delete_term` queues a `DeleteOperation` holding a boxed `TermWeight`. With scoring off, it still carries a `Bm25Weight` with a fresh 1 KiB tf cache (`Arc<[f32; 256]>`) and an `Explanation`: about 1.3 to 1.4 KB a delete.
- **A replayed `reindex_log` entry deletes twice,** once in the torrent index and once in the file index (`Indexer::catch_up_counted`). About 2.9 KB an entry was measured at 300k and 1M: the swap's anon rise over the entries it replayed ("Measured" below, the "before" columns).
- **The queue keeps its operations until a commit** applies them to the uncommitted segments.
- **`swap_catch_up` committed once, at its end.** Main's enrichment logs one entry a torrent while the build runs, and the build followed the log only to its start's snapshot, so about 62 % of N entries were left to the swap's single commit: about 1.8 KB a torrent at the swap.

## Calls
- **The swap's catch-up commits every `rebuild_commit_docs`** (50,000). That bounds the queue at about 100,000 deletes, about 140 MB.
  - **Readers can't see these commits.** They're the new index's own, in its own folder. Nothing reads it until the swap replaces the serving index, after the final commit.
  - **A crash mid-catch-up** leaves a complete index whose watermarks the next start's live indexer resumes from, as a crash between the rename and the old single commit already did.
- **The build follows the store past its snapshot** to its current head while what's left (ids plus `reindex_log` entries, at most) is more than one commit's worth. The swap then starts at most a commit's worth behind, so the live indexer's pause is short too.
  - **A burst is followed:** a round in which what's left grew (a bulk write to `reindex_log`) doesn't end the following. Only `FOLLOW_PATIENCE` (3) rounds in a row without a new low in what's left do: a log that outgrows the build round after round is then left to the swap. The rounds are measured against the lowest seen, not the round before, so a backlog that oscillates (1,000, 999, 1,000, 999 …) ends too. Its memory is bounded by the swap's commits; its time isn't, and the old index stays frozen meanwhile, so that case is the runner's to judge if it's ever seen.
  - **Runner's calls** (§2.26): `FOLLOW_PATIENCE` = 3, and `rebuild_commit_docs` (50,000) as both the swap's commit cadence and the threshold at which the build stops following.
  - **A failed read of the store's head** (a busy database) is counted in the progress's `errors` and logged (`search.rebuild_retry`), and tried once more after a poll before the rest is left to the swap.
  - **The progress's `total` counts torrents only.** It rises by the torrents the build follows on to, but not by the `reindex_log` entries it replays. Where the store grows little and the log a lot (10M's enrichment), it can read 100 % through a long replay. The backlog isn't in the progress.
- **A stop during the swap's catch-up ends it after a commit:** a shutdown doesn't wait for a long log to drain. The new index is complete on disk, so the next start serves it and its live indexer follows the store from its last commit.
- **Each intermediate commit can start merges,** which the swap's `finish` then waits for while the live indexer is paused. At 1M the swapping phase took under a second; it's watched at 10M. Their disk use isn't sampled during the swap: it shows only in the single disk reading after the swap (G-rebuild-10M's `index_after_swap`).
- **Target** (runner, §2.26): the rebuild's peak is the build phase's peak plus at most 300 MB at the swap.
- **Left for a follow-up, if wanted:** a lighter delete target (a `Query` whose `Weight` has no score cache) would cut a delete to about 100 B. That also lowers the live indexer's memory between its commits.

## Measured (repro, not testerbox)
The upgrade as G-rebuild-10M runs it, on a 4-core, 15 GiB container. A synthetic Bitmagnet source (82 % with no file list, about 2.8 files a torrent) went through v0.5.1's import and its drain to v5. Then main started on a copy, with the server's RSS read every second beside `/api/status`. MB is 10⁶ bytes.

| Anon (MB) | 300k before | 300k after | 1M before | 1M after |
|---|---|---|---|---|
| Build phase peak | 365 | 562 | 546 | 794 |
| … before the build replays any entry | | 128 | | 224 |
| Swap peak (finishing, swapping) | 886 | 599 | 2,303 | 688 |
| Swapping phase | 30 s | under 1 s | 88 s | under 1 s |
| Entries the build replayed | 111,000 of 300,000 | about all | 381,000 of 1,000,000 | about all |
| Idle after the swap | | 229 | 338 | 373 |

"After" is this PR's head. An earlier head (the follow rule without its patience) gave the same picture: 571 and 597 MB at 300k, 774 and 631 MB at 1M.

- **The swap is no longer the peak:** 37 MB above the build's peak at 300k and below it at 1M, inside the runner's target of the build peak plus at most 300 MB.
- **The build peak rose,** because the build now replays what the swap used to. During the replays it sits on a plateau, not a slope: at 1M, 662 to 769 MB from 495,000 to 943,000 entries replayed. That's one commit window of deletes (about 145 MB) beside the build's writer and the old index's live indexer, which replays the same entries. At 300k the replays end before the plateau is reached.
- **Before any replay, the build's anon rises about 0.14 KB a torrent indexed** (128 MB at 300k, 224 MB at 1M, peaks before the first replay). The re-judge runs over the same span. Two scales can't say whether this is a slope that continues or a ceiling. **Follow-up `X-rebuild-mem-slope`** (runner): measure it at 2M or more, and attribute it to the re-judge or the index segments.

## Tests (`crates/search/src/rebuild.rs`)
- `the_swaps_catch_up_commits_as_it_goes`: 1,000 entries; the most held uncommitted stays under `commit_docs` plus two batches.
- `a_crash_mid_catch_up_resumes_from_its_last_commit`: 1,025 entries, so 25 are uncommitted at the crash; the next writer keeps the committed progress and replays only what was lost.
- `a_stop_ends_the_swaps_catch_up_after_a_commit`: a stop ends the catch-up right after a commit, short of the head.
- `the_build_follows_the_log_past_its_snapshot`: 600 entries logged after a resumed build's snapshot leave the swap at most `rebuild_commit_docs` behind (600 without the fix).
- `a_log_growing_at_the_finish_is_left_to_the_bounded_swap`: 2,000 entries logged once the build waits to finish are taken by the swap within the bound.
- `a_log_outgrowing_the_build_is_followed_only_so_long`: a log growing more each round is followed for one round that set a low plus `FOLLOW_PATIENCE` that didn't, then left to the swap within the bound.
- `an_oscillating_log_is_followed_only_so_long`: 200, 199, 200, 199 … entries a round: two lows, then `FOLLOW_PATIENCE` rounds; it fails if the rule compares with the round before.
- The commit-cadence tests fail with the swap's commits removed, the follow test with the following removed, and the last with the patience rule removed or cut to one round.
