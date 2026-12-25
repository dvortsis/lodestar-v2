# X-index-bytes decisions (schema v10)

G-import-50M entry 2 measured the torrent index at 658.6 B a torrent at 46.76M torrents, against the 560 B line (`INDEX_BUDGET`, §3; the line is the owner's and is unchanged). Step 0 split the 99 B and listed options a to h. The runner ruled on 2026-12-21T23:02Z: build a, b, c and e as one schema bump, v9 to v10; measure d but don't build it; f, g and h are out. On 2026-12-22, after the 46.8M library measured 637.9 B, the runner added d and two small additions, the filter's size and "every content file is findable", to the same bump. This file supersedes nothing; it adds to `2026-11-15-X-index-bytes-1m.md`.

## What v10 changes (`crates/search/src/schema.rs`)
- **(a) `id` isn't stored.** Every id the product reads comes from its fast column (`index.rs`, `lease.rs`); only a test read the stored copy. Only `name` is stored now (`schema::tests::only_the_name_is_stored_and_numbers_have_no_norms`).
- **(b) No fieldnorms on `id` and `payload_sig`.** `INDEXED` adds them to a numeric field, which is never BM25-scored. `id` is now `set_indexed().set_fast()`; `payload_sig` is a column only (below), so it has none either. No u64 field has fieldnorms (same test).
- **(c) The docstore is zstd at level 3 over 16 KiB blocks** (`schema::settings`), where it was Tantivy's default LZ4 over 16 KiB. It holds only the names. The block size stays 16 KiB, so a stored name still costs one block read. It's written into the index's `meta.json`, and each store file names its own compressor, so v9's LZ4 stores still read while v9 serves.
- **(e) 32-bit index terms for the signature, title-identity and MinHash keys.**
  - **The term is `schema::narrow(key)`:** the key's two 32-bit halves xored. Both halves count: `title_identity` is FNV-1a, whose low bits mix least.
  - **`payload_sig` becomes a fast column only, and a new field, `payload_sig_key`, holds its 32-bit term** (indexed only, no fieldnorms). One Tantivy field has one value for both its column and its term, so the 64-bit column and the 32-bit term need two fields. It's the one new field (`schema::V10_FIELDS`). It isn't tracked on its own in `population.rs`: it's written with `payload_sig`, so `payload_sig`'s population stands for both.
  - **`title_identity` and `group_minhash` keep their fields and hold 32-bit terms.**
  - **Every match on a 32-bit term is checked against the 64-bit column** (`crate::key::KeyQuery`): `payload_sig_key` against `payload_sig`, and `title_identity` against `group_key`, which holds the same value (GS-2b). A document is kept only where its column holds the key itself. So it matches exactly what a 64-bit term matched. Every path that read those terms now goes through it:
    - `sig:<signature>`;
    - `sig:<info hash>`, after the reference resolves (`SamePayload`);
    - `SearchIndex::query_payload_sig`;
    - `SearchIndex::query_title_identity` ("other versions");
    - the similar-payload window's exclusion of identical clones (`torrents_with_minhash_bands`' `except_sig`);
    - collapse's group members (`collapse::members`, the leapfrog over each group's postings), checked per document against `group_key`.
  - **MinHash band terms aren't checked in the index:** there's no 64-bit band column. A band match was already a candidate that the API confirms on the stored sizes (`compare.rs`'s `similar_to`), so a shared 32-bit term never makes a torrent "similar".
  - **A shared band term can take places in the capped candidate window** (`SIMILAR_CANDIDATES`, the highest ids first). Real similar payloads with lower ids can then go unread, as step 0 foresaw ("a negligible extra candidate load"). The window then reports more matched, and the API marks the list truncated, so the cut is never silent (`every_key_path_holds_under_a_forced_collision`). By chance it needs a query's band to share its term with a band held by more torrents than the window. Anyone can already fill the window with real near-copies of a payload at 64 bits, so a deliberate collision adds no new way to do it. **Flagged to the runner:** keeping `group_minhash` at 64 bits instead would cost back about 7.5 B a torrent (the table below).
  - **`payload_sig_flags` stays 64-bit.** It has no column to check a narrow term against, and it's written only where the flags' variant differs from `payload_sig`, so it costs under 0.6 B a torrent (below the report's smallest line).

- **(d) No info hashes in the index: SQLite resolves them** (`crates/search/src/hashes.rs`).
  - **`hash:` compiles to the ids the store gives it.** `sig:<info hash>` finds its reference torrent the same way. `Serving` gives every index it serves a source of its own, `StoreHashes`: up to four idle read-only connections, so a look-up waits for neither the writer nor another search.
  - **Every torrent stored under the hash,** not `Store::find`'s first one. One torrent's own hash can be another's truncated v2 hash, and v9's index matched both.
  - **One look-up per query,** however many hashes it names. The limits are unchanged: 64 clauses and 2,048 bytes.
  - **The accepted forms are unchanged:** 40 hex digits, bare or after `hash:`, and a magnet link's btih. No prefix or partial hash was ever accepted.
  - **A hash that isn't stored matches nothing. A store that can't be read is an error, never an empty answer.** A search returns the error. An alert keeps its watermark and runs again, so a failure can't lose it; the first search of an alert run used to compile through a path that couldn't fail.
  - **A busy database** is retried every 20 ms until the search's own deadline or cancel, and for at most 5 s in all. A new connection opens under the same rule.
  - **A promoted torrent's own pass** has no watermark to keep, so a failed look-up fails that pass and the torrent stays queued (`a_promoted_torrent_waits_out_a_failed_hash_look_up`).
  - **When it's looked up:** each time a query is compiled. Alerts, live counts, promoted torrents, feeds and hidden counts keep the parsed query and compile it on every run, so a hash stored later is found by the next run. A lease is pinned to one snapshot and keeps its ids with it: its later pages, facets and removal counts reuse them.
  - **The segment cache's key carries the ids,** so a hash that gains a second torrent isn't answered from an old entry.
  - **A torrent that isn't served** (`flags::UNSERVED`: it waits to be judged) reads as not stored. The index drops such a torrent anyway, and `serving_reads.rs` in `crates/store` holds every reader to it.
  - **One accepted difference from v9** (the runner, 2026-12-22): between a torrent's deletion and the index's next commit, v9 counted it and the API then dropped it, so a `hash:` search could say 1 with nothing listed. v10 says 0. What's listed is the same.

## The filter's size and every content file
- **The filter's size:** `filter_size`, a fast column. It's the sum of the sizes of the files that don't count as padding by the one shared rule (`lodestar_classify::payload::honoured_padding`). It's **written only where it differs from the stored `size`.** A partial file list keeps the stated size, and so does one the store refuses to read.
  - **The filter's file count** is `filter_files`, in the same way (the runner, 2026-12-23): how many of the listed files don't count as padding, written only where that isn't the stored `file_count`. A partial list counts what it lists, as the filter does.
  - **Only a filter rule's own search reads them** (`SearchIndex::query_rule`: `aside_for` in `crates/api/src/filters.rs`): this value where there is one, else `size` or `files`. What's shown, sorting and a user's own `size:` and `files:` read those, as before.
- **Every content file is findable:** the file index, and the torrent index's size-bucket terms with it, cover every file that doesn't count as padding by the same rule.
- **This changes architecture §8 (flagged to the owner by the runner):** BEP 47 hidden files were skipped in the file index and are now indexed, since they're content. So a `file:(…)` search and a hit's matched files can now name one. Plain words, `path:` and `ext:` already found them. §8's text is corrected in this PR.
- **Smart coverage is unchanged:** in a pack of more than 1,000 content files, small documents, images and other files are still left to the torrent's paths.
- **Both start once v10 is built;** v9 keeps answering meanwhile.
  - **While an index without the two serves, a rule on the size or the file count puts aside more than it matches,** until the filter has judged them (`aside_for`; the runner, 2026-12-23). Where that's more than a change may put aside (`MAX_ASIDE`), it's searched by what's shown, and the re-judge of every stored torrent judges the rest.
  - **On v10 a rule is searched by what the filter reads.** One that matches more torrents that way than a change may put aside (100,000) puts none aside; the re-judge of every stored torrent hides them.
- **A rule that excludes a `largest:` puts aside more than it matches** in the same way, on any index: the filter reads no largest file where all are padding (`aside_for`).
- **The index and the filter agree on both:** `crates/api/tests/rule_aside.rs` tries exact sizes and counts, negations and limits over whole and partial file lists and every kind of padding. What a rule puts aside is exactly what the filter then hides.

## The upgrade from v9
- **The bump goes through the existing schema-version handling.** v10 is a new `v10-t2` folder, built in the background while v9 serves, then swapped in.
- **v9 serves every key search meanwhile.** It's read by its own full-width terms. `Fields::narrow_keys` is true only where the index has `payload_sig_key` (`index.rs`, `narrow_keys`). On an older index:
  - `sig:` reads `payload_sig`'s own 64-bit term, with no column check;
  - `title_identity` and `group_minhash` are read with full keys.
- **`payload_sig_key` is never reported as missing on its own.** On v9 its `payload_sig` answers `sig:`, so nothing a search reads is missing there; an index from before v6 already reports `payload_sig`.
- **Test:** `tests/rebuild.rs::a_v9_index_serves_its_full_keys_while_v10_is_built` builds a v9 index as v9 left it: v9's schema, 64-bit terms, `id` stored, an LZ4 docstore. It then checks, while v10 is built:
  - `sig:` and the payload narrowing find each signature's torrents;
  - "other versions" finds each identity's torrents;
  - the MinHash window finds its candidates;
  - nothing is reported missing.

  After the swap, v10 gives the same answers. Its docstore is zstd, `id` is unstored and has no norms, `payload_sig` is a column only, and every term of the three key fields is under 2^32.

  The test does the same for info hashes (v1, v2, one shared by two torrents, unknown; alone, negated, as an alternative, and in `sig:`), and shows that both additions start at the swap. The next start then rebuilds nothing.
- **The older-index helpers in that test file now build from v9's schema** (`v9_schema`), so the v5 and v7 fixtures keep `payload_sig` indexed, as those versions had it. `build_old` now writes each torrent's stored record into its document, so the v9 fixture's identity terms are real.

## Files a stop leaves behind
testerbox's 46.8M index held 5.7 GB in 4 segment files that no live segment used, after a normal stop.
- **The likely cause:** a stop doesn't wait for a running merge. The merge's files then belong to no commit. Reproduced on a small index: a merge stopped partway left all of its files.
- **They go at the next start:** the live indexer opens a writer, which first collects every file no commit refers to (`unfinished.rs`, X-index-enospc-recover). Opening the index only to search it doesn't.
- **No change to the product, one regression test:** `disk::tests::the_next_writer_removes_what_a_stopped_merge_left`. Waiting for the merge instead would hold up a stop for as long as the merge takes.

## Info hashes, sizes and files: the tests
- `crates/search/tests/hashes.rs`: what each form finds, one look-up per query, a hash stored later (search, alert, live count, promoted torrent), a failed look-up and the alert that then arrives once, the cache, a lease's pages, facets and removal counts, and a locked database.
- `crates/search/tests/content_files.rs`: a rule's `size:` and `files:` against a search's, findable files, and a property test that compares both with the store's own file lists, partial ones too.
- `crates/api/tests/rule_aside.rs::a_size_rule_puts_aside_by_the_content_files_sizes`.
- `crates/api/tests/floor_invariant.rs` checks that the index lets a floored torrent go. It asked the index by hash, which now asks the store, so it keeps its own record of what the index took.

## Collisions: the tests
"A forced 32-bit collision must not produce a false match or drop a true one" (the runner's ruling):
- `key::tests::colliding_keys_share_a_term_and_nothing_else`: the keys the tests use share a 32-bit term.
- `key::tests::a_forced_collision_matches_only_the_full_key`: `KeyQuery` on colliding signatures and identities finds only the full key's documents. A key that no document holds finds nothing, though its term exists.
- `key::tests::every_key_path_holds_under_a_forced_collision`: through `SearchIndex` on colliding documents:
  - `sig:<signature>` and `sig:<info hash>`;
  - `query_payload_sig` and `query_title_identity`;
  - the MinHash window, whose exclusion of identical clones leaves out exactly the full signature's torrents. The colliding band's torrent is a candidate, as designed, and a window too small for every candidate says more matched.
- **What a check costs:** a 32-bit term's postings are read with the key's column for each one. A key whose term it shares with a big signature (a flood of clones) reads that signature's postings too. An older index's terms aren't checked, and their counts come from the term dictionary, as Tantivy's own term query counts them (`KeyQuery`'s `count`).
- **Collapse:** every collapse test's fixture now runs on colliding groups (`collapse/tests.rs`, `group_key`: each odd group shares its term with the even group before it). The existing exact checks (every group once, `others` counts, paging, the groups estimate) hold under collision.
- **Each of these fails without the column check.** With the check disabled, 3 key tests and 5 collapse tests fail.
- **One fixture change: the collapse fixture's writer heap is 15 MiB → 64 MiB.** Where Tantivy split a segment on a full heap moved with v10's smaller documents (segments of 8,001, 8,001, 8,001, 6,328, 5,671 and 3,998 documents, where main split at 8,001 ×4 and 3,998 ×2). That moved the groups estimate's slices (its sliced error went from 0.099 to 0.22 on the same documents). The fixture says "`n` torrents in `segments` segments", and with the room it now builds exactly that: 2 segments of 20,000. The estimate's error there is 0.109, under the stated 0.12. The bound itself is unchanged. **Flagged to the runner (not this slice's to fix):** the same documents split as the smaller heap split them give 0.22, so the stated bound holds for some segment splits and not others.

## Measured: v10 as merged (`size-report`, seed 1, 2026-12-23Z)
Live segments, B a torrent. v9 is main at c3f0c93d. Both were measured on the same machine.

| Corpus | Torrents | Torrent index, v9 | v10 | File index, v9 | v10 |
|---|---:|---:|---:|---:|---:|
| Default (the CI gate's run) | 50,000 | 551.5 | 473 | 789 | 789 |
| Open vocabulary, real-shaped file lists | 50,000 | 577.0 | 496.6 | 687 | 687 |
| Default | 1,000,000 | 508.4 | 428.6 | 763 | 763 |

- **The lines are unchanged:** 560 B for the torrent index, 800 B for the file index. v9 was over the first on the open corpus; v10 is under it. The store plus the torrent index at 1M goes from 1,408.6 to 1,328.8 B, against 1,536.
- **`filter_size` costs next to nothing.** No generated torrent has a value, so it's 0 above. In 500,000 bare documents the column took 0.06 B a torrent where 1% hold a value, and 0.58 B where 10% do. `filter_files` took 0.03 B where 1% hold a value, and up to 0.3 B where 10% do. The file index is the same size, since these corpora have no hidden files.
- **`hash:` at 1M,** the browse cache emptied before each search, four rounds, on a machine doing other work:

| Search | p50 | p95 |
|---|---:|---:|
| One stored hash (1,000 a round) | 0.14–0.16 ms | 0.19–0.25 ms |
| One hash that isn't stored (1,000 a round) | 0.11–0.12 ms | 0.16–0.18 ms |
| 40 stored hashes in one query (1,000 a round) | 0.74–0.78 ms | 0.96–1.00 ms |

  The slowest single search was 110 ms, in the first round after the build: the cold one.
- **A v9 library of 1M rebuilds:** 8 min 42 s on this 4-core machine, from the index main's v9 build made. v9 answered from 51 ms after the start; 1,028 searches meanwhile each found all 633,902 matches, the slowest in 22 ms. The next start opened v10 at once and rebuilt nothing (`tests/rebuild.rs` holds both).

## Measured before option d: a, b, c and e (`size-report`, seed 1, 2026-12-21Z/22Z)
Live segments, after the final commit and merge. Step 0's figures are main's v9 (30850157c1).

| Torrents | Step 0 (v9) | v10 | Change | Segments |
|---|---:|---:|---:|---|
| 50,000 (the CI gate's run) | 550.4 | 514.3 | −36.1 | 3 |
| 200,000 (`--dataset`) | 507 | 468.8 | −38.2 | 1 |
| 1,000,000 (`--dataset`) | 506.9 | 468.7 | −38.2 | 5 |

By field (B a torrent):

| Field | 50k v9 → v10 | 200k v9 → v10 | 1M v10 (parts) |
|---|---|---|---|
| docstore (v9: `id` and the name, LZ4; v10: the name, zstd) | 36.6 → 23.9 | 36.6 → 23.8 | 23.8 |
| payload signature (`payload_sig` + `payload_sig_key`) | 30.6 → 22.2 | 29.5 → 20.0 | terms 9.1, postings 2.9, column 8.0 |
| `title_identity` | 20.9 → 13.8 | 19.0 → 11.6 | terms 8.7, postings 2.9 |
| `group_minhash` | 19.5 → 12.9 | 18.6 → 11.1 | terms 8.5, postings 2.6 |
| `id` | postings 2.5, terms 1.7 (v10) | postings 2.9, terms 1.6 (v10) | postings 2.9, terms 1.6 |

- **The 1M figure is −38.2 B, at the low end of step 0's 40–50 B for a + b + c + e.** Step 0's probe puts the 32-bit keys' saving higher at scale: a 64-bit unique key's terms grow past 2^21 documents (20.1 → 22.2 B), and a 32-bit key measured 11.3 B against 20.7 B at 4M. The docstore saves more on longer real names. So the saving at 46.8M should be more than measured here. testerbox's `index-stats` run measures it.
- **The CI size gate:** the 50k gate measured 514.3 B against 560 at this point. No expected numbers are checked in for it beyond the budget itself (`size-report.rs`'s constants and the workflow's step). So there was nothing to update; this file records the new figure. The 560 B line is unchanged.

## Measured: regex verify at 1M (option c's check)
The torrent index on the 1M dataset above (5 segments, zstd docstore). The probe used search-bench's regex class: 400 queries, the same four shapes, seed 1, each with the browse cache emptied first, through `search_with_fallback` and loading each hit's row, as search-bench times it. On an otherwise idle 4-core machine.

| Run | p50 | p95 | p99 | max |
|---|---:|---:|---:|---:|
| 1 | 6.2 ms | 164.2 ms | 257.5 ms | 333.3 ms |
| 2 | 5.9 ms | 163.9 ms | 262.0 ms | 337.3 ms |

- **p95 is 164 ms, under the 500 ms Regex budget (§3).** CI's 200k search-bench also holds the regex class to its baseline (4× and 1 ms).

## Option d, measured before it was built
On the same 1M index, 1,000 random stored torrents' info hashes, two rounds. The probe isn't committed. Each lookup ran with the browse cache emptied first.

| What | p50 | p95 | p99 |
|---|---:|---:|---:|
| `hash:` now (the `hash` term, full search path) | 0.123–0.135 ms | 0.163–0.183 ms | 0.203–0.241 ms |
| SQLite `Store::find` (the info-hash index) alone | 0.009–0.011 ms | 0.021–0.031 ms | 0.032–0.041 ms |
| `Store::find`, then the one-term search | 0.121–0.123 ms | 0.164–0.166 ms | 0.192–0.200 ms |

- **What the last row models:** d would compile `hash:` to the `id` term that SQLite resolves. The probe times the SQLite lookup followed by the same one-term search. It assumes a unique `id` term costs about what a unique `hash` term does.
- **On that model, d adds about 0.02–0.03 ms at p95** (SQLite's lookup), within run-to-run noise of the search itself.
- **d would save about 43–45 B** (step 0: `hash`'s terms and postings) and would join this v10 bump. The runner added it to v10 on 2026-12-22 (above).

## Not in this slice
- **f, g and h are out** (the runner's ruling). Term frequencies and positions are unchanged.
