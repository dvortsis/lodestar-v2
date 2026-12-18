# X-reindex-dedupe decisions

The live indexer replays `reindex_log` entry by entry. The brief asked for each torrent to be indexed once per catch-up batch. Measuring first showed that per-batch dedupe would save almost nothing, and where the waste actually is.

## What the measurement showed
`bench/examples/reindex-replay.rs` (run locally, not in CI):
1. It stores, enriches and indexes N synthetic torrents.
2. It then imports N more, merges a new source into every tenth stored one, and runs the enrichment pass the new ones get.
3. The index doesn't follow until the end. Each run then catches up a copy, the way the live indexer does (steps of 1,000, a commit every 5,000 documents).

- **A torrent's entries are rarely close together.** At N = 100k the import writes 110,000 entries on 110,000 distinct ids (1.00 per id), and at 1M, 1,100,000 on 1,100,000. In an earlier shape with a merge into every torrent plus enrichment of every torrent, there were 2.00 entries per id, but each id's two entries were a whole pass (about N entries) apart. Either way, no id repeated within a step of 1,000, nor within 10,000 (nor within 1,000,000 at 1M).
  - So per-batch dedupe saves nothing on an import.
  - A look-ahead would need a window as long as the import, which is unbounded memory at 10M–50M.
- **The waste is entries for torrents the catch-up adds itself.** 100,000 of the 110,000 entries name new torrents: enrichment logged them before the index reached them. The index then adds each new torrent from its row, already enriched, and meets its entry after, because the merge entries come first in the log, so the adds run ahead. Replaying that entry rebuilds the same document. That's about half the indexer's work during an import.

## The change (runner, step 0 approved)
- **Covered entries.** Each catch-up step reads the log's head before it reads the new rows it adds.
  - An entry's write commits in the same transaction as the entry, so every entry at or below that head is already in the documents the step built.
  - Each index side keeps spans `(lo, hi, head)`: the ids a step added, with the head read before their rows were.
  - A replayed entry whose torrent falls in a span with head ≥ its seq is **covered**. It moves the watermark as before, with no store read, no delete and no add.
- **Why an entry at or below the head is in the rows read after it** (the runner's condition), noted at the head read in `catch_up_counted`:
  - An entry's seq is issued inside the write transaction that makes its change (`INSERT INTO reindex_log` beside the change), and SQLite runs one write transaction at a time. An entry the head read can see is committed, and so is its change; an uncommitted one is invisible to the head too.
  - The store's reader runs each statement in autocommit, each on a snapshot at least as new as the one before, so the row reads after the head read see at least what it saw.
- **A span covers only ids its step read** (the runner's condition). That's `(lo, hi]` of what `catch_up_new` walked; an id it found absent was read as absent.
- **Superseded entries** (the runner's optional skip). Of a torrent's entries in one step, only the last is applied: an entry is replayed from the row as it is now, not as it was logged, so an earlier one adds nothing the last won't. It's bounded by the step size. It counts with the covered entries.
- **Unchanged:** the watermark, the cursor, crash-resume and SEARCH-06's rule that every read comes before a watermark moves. A covered entry reads nothing, so it can't fail.
  - A change or a deletion logged after the head has a higher seq, so it isn't covered.
  - The blue/green build's `Rebuild::step` uses the same `Indexer`, so builds skip the same entries.
- **Bounded:** spans are dropped once their head is at or below the side's `reindex_seq`, since no later entry can be covered by them. Past 4,096, the two oldest merge into one with the lower head, which covers fewer entries and never a wrong one. They merge only when one starts where the other ends; across a gap (ids no step read) the older span is dropped instead, losing skips rather than covering unread ids.
  - That's about 100 KB per side at most, whatever the store size: no id set grows with the corpus at 50M.
  - The spans live in memory only. A restart, or a writer reopened after a failed step, starts with none and only replays what it could have skipped.
  - STORE-03's `drop_above` clears them, since the documents they name may be gone.
- **Counters:** `CatchUp::covered` counts the covered and superseded entries, as part of `replayed`, so they still count as progress. The live indexer's `indexed` counter (`search_indexed_total`) leaves them out, because no document was rewritten. Its row in `docs/metrics.md` says so; `covered` isn't exported.

## Cost and gain
- **Cost:** one `reindex_head()` read per step (two primary-key lookups) and a binary search per replayed entry.
- **Gain, catch-up time on the same snapshot before and after:**

| N | Before | After | Covered entries |
|---|---|---|---|
| 100k | 111.2 s | 56.6 s | 100,000 of 110,000 |
| 1M | 1,053.7 s | 554.7 s | 1,000,000 of 1,100,000 |

Those are on the cloud sandbox (4 vCPU), release build, each run on a fresh copy of one snapshot, with the before binary built from main 6bb75504. The after figures were measured before the superseded-entry skip was added; that skip finds nothing to skip in these shapes (no repeats within a step).

## Tests
- **`entries_the_steps_own_adds_hold_are_covered_and_later_ones_applied`:** an import's ten new torrents, logged before the index reaches them, are added with all ten entries covered, and the watermark moves past them. A rename and a deletion logged after the add are still applied.
- **`covered_entries_give_the_documents_a_fresh_index_has`:** with steps of 3, so entries are met both before and after their torrent's add, and with rows changed again after their first entry, the index matches one built fresh from the final rows.
- **`fresh_spans_cover_their_ids_up_to_their_head`:** what a span covers, what's forgotten, the merge past the cap, and a gap that drops the older span instead of merging over it.
- **`a_write_after_the_steps_reads_is_applied`:** a write that commits right after a step loads its first new row (a test hook inside `catch_up_new`) is applied, not covered. It would be covered, leaving the document as the row was, if the head were read anywhere after that row: checked by moving the head read to just after `catch_up_new`. A write still uncommitted during a step isn't seen or covered, and is applied once it commits.
- **`a_torrents_earlier_entries_in_a_step_are_superseded`:** of three entries for one torrent in a step, only the last is applied, from the current row.
- **`each_side_covers_only_the_ids_it_added`:** with the torrent index ahead of the file index, each side's span holds only the ids that side added in the step. It fails if both sides use the lower watermark as the span's start.
- **`a_build_with_live_writes_gives_the_same_documents_with_or_without_skips`:** two indexes catch up in lockstep while the store takes new torrents, renames, deletions, merges of a new source bit (logged by the store), list-pending put-asides and releases, and entries logged before and after the index reaches them. One has the skips and one replays every entry (a test flag), and they end with the same documents: every torrent's stored torrent document and file documents compared field by field per id (flags, privacy, the `type:` tag and the rest), the same document counts in both indexes, and the same hits by name and by `source:`. A blue/green build's `Rebuild::step` is this same catch-up.
