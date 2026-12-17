# X-delete-weight-lite decisions (#1540)

A lighter delete target for the search index, the follow-up `2026-12-17-X-rebuild-swap-mem.md` named. The runner's brief and go, 2026-12-17.

## What it changes
- **Every per-document delete of the index goes through `delete::TermDelete`** (`crates/search/src/delete.rs`): the live indexer's, and `catch_up_counted`'s, which the build's follow and the swap's catch-up also use. tantivy's `IndexWriter::delete_term` queues a `TermQuery` weight: a BM25 weight with a fresh 1 KiB term-frequency cache even with scoring off, kept until the next commit. `TermDelete`'s weight is the term alone.
- **The documents deleted are tantivy's, exactly.** Its scorer is the term's postings (`IndexRecordOption::Basic`), as `TermQuery`'s is with scoring off. A field that isn't indexed has no postings: there it hands over to `TermQuery` itself, which reads a fast field instead or fails and deletes nothing. The index's own delete fields (`id`, the file index's `torrent`) are all indexed.
- **No change to the on-disk format or the index version.** tantivy applies a delete the same way whatever its weight: the matching documents leave the segment's alive bitset.
- **The two range deletes stay tantivy's `RangeQuery`:** one per side a catch-up, not one per entry.

## Calls
- **tantivy's delete semantics are pinned by a property test that runs on every `cargo test`** (`delete::tests::deletes_exactly_what_delete_term_does`): random sequences of adds, deletes and commits over duplicate ids, on an indexed, a fast-only and a stored-only field, must leave the same documents alive as tantivy's `delete_term`. A tantivy upgrade that changes how `delete_query` applies a weight, or what `delete_term` deletes, fails it. It fails with the scorer cut to nothing.
- **No `unsafe` and no fork:** `delete_query(Box<dyn Query>)`, `Weight`, `ConstScorer`, `EmptyScorer` and `read_postings` are tantivy 0.27's public API.
- **`delete::delete_term` never fails,** as tantivy's: if `delete_query` ever erred (this weight can't), it falls back to tantivy's own.

## Measured
**A queued delete** (tantivy 0.27.0, 100,000 or 1,000,000 deletes queued on a u64 indexed field, then committed):

| Per delete | `delete_term` (main) | `TermDelete` |
|---|---|---|
| Live heap (counted) | 1,216 B | 72 B |
| RSS under mimalloc, 100k queued | 1,279 B | 0 B (inside pages mimalloc already holds) |
| RSS under mimalloc, 1M queued | 1,468 B | 52 B |

**The rebuild and the live indexer at 1M** (the X-rebuild-swap-mem fixture and container: the 1M v5 store from v0.5.1's import, then main and this branch on copies, the server's RSS read every second). Anon MB, 10⁶ bytes:

| Anon (MB) | main | this branch | change |
|---|---|---|---|
| Build phase peak | 803 | 535 | −268 |
| Swap peak (finishing) | 750 | 510 | −240 |
| Idle 2 min after the swap | 363 | 380 | +17 |
| Live indexer, 300,000 `reindex_log` entries replayed (default `commit_every`, 2 s) | 442 | 306 | −136 |

- **The build and swap fell by about twice what one writer's window would explain** (100,000 deletes, about 120 MB): during the build, the build's writer and the old index's live indexer each hold a window of deletes for the same entries.
- **Rebuild time was the same** (321 s and 316 s to the swap); the live replay of 300,000 entries took about 50 s either way.
- **Idle is noise:** nothing is queued then.
- **The live indexer's run** logged 300,000 entries at once into the served 1M store (two deletes each) and read the peak over the replay. Its 2 s commits bound what it holds, so its saving follows its replay rate, not the store's size.

**At 10M:** the deletes held at once are bounded by the commit windows (`rebuild_commit_docs`, 50,000 entries, at the build's and the swap's writers; 2 s at the live indexer's), not by the store's size. So the saving at 10M's build and swap peaks is about the same as at 1M, about 250 MB, from what r4 measures on main. The other growth X-rebuild-swap-mem found (`X-rebuild-mem-slope`, about 0.14 KB a torrent before any replay) is separate and unchanged.

## Tests (`crates/search/src/delete.rs`)
- `deletes_exactly_what_delete_term_does`: the property test above, 96 cases.
- `a_delete_reaches_only_what_was_added_before_it`: a delete reaches documents added before it in the same commit, not after.
- `an_absent_term_deletes_nothing`, `uncommitted_documents_are_deleted_too`.
- `a_field_that_isnt_indexed_deletes_as_tantivy`: a fast-only field deletes through its fast field, a stored-only field deletes nothing, both as tantivy.
- The existing search suite (rebuild, live indexer, catch-up) passes unchanged.
