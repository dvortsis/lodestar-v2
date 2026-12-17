# X-delete-weight-lite decisions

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
MEASURED

## Tests (`crates/search/src/delete.rs`)
- `deletes_exactly_what_delete_term_does`: the property test above, 96 cases.
- `a_delete_reaches_only_what_was_added_before_it`: a delete reaches documents added before it in the same commit, not after.
- `an_absent_term_deletes_nothing`, `uncommitted_documents_are_deleted_too`.
- `a_field_that_isnt_indexed_deletes_as_tantivy`: a fast-only field deletes through its fast field, a stored-only field deletes nothing, both as tantivy.
- The existing search suite (rebuild, live indexer, catch-up) passes unchanged.
