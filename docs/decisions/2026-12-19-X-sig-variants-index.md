# X-sig-variants-index decisions (#1581)

The search index holds each payload signature variant: `payload_sig` (`lodestar_classify::payload::payload_sig`) and the variant the padding flags alone give (`payload_sig_by_flags`), both of which CS-8a reads. `sig:` and the put-aside on a signature change (X-sig-change-aside, #1567) read both (architecture §6, §8, §20). The runner approved the design at step 0 (2026-12-19).

## The index change
- **A new field, `payload_sig_flags`: schema v9 (runner, option A).**
  - It's a u64 in the inverted index only: not a column, not stored.
  - It's written only where the flags' variant exists and differs from `payload_sig`, so most documents don't have it.
- **Why not a second value in `payload_sig`:** that field is also a fast column. The "same payload as this torrent" lookup (`sig:<info hash>`) reads the reference's signature from it, and a second value would make which one it reads depend on column order.
- **`sig:<16 hex>` matches either variant** (runner: the filter treats both as the same payload, so search agrees). It compiles to `payload_sig = s OR payload_sig_flags = s`, so a negated `-sig:` leaves out both.
- **Ranking (runner):** each `sig:` term scores a constant, a match by `payload_sig` (1.0) above one by the flags' variant alone (0.5). In a relevance-sorted `sig:` search, identical copies rank above flags-variant matches, rather than whichever variant is rarer winning on IDF. `sig:<info hash>` scores its `payload_sig` matches the same way.
- **What reads only `payload_sig`, unchanged:**
  - `sig:<info hash>`: a torrent's own signature, and the torrents that hold it as theirs;
  - the similar-payloads group's exclusion of identical clones.
- **Reading `payload_sig` alone, in this PR:** the identical-clones group (`compare.rs`) and the filter's payload check (`filters.rs`, `payload_specific`). Each ranks a capped window of candidates (200 and 16) and confirms each on its stored files, so they search by `payload_sig` alone (`SearchIndex::query_payload_sig`), as `sig:<info hash>` does: a torrent that holds the signature only as its flags' variant would never confirm and would only take a place in the window.
  - A torrent that holds a signature only as its flags' variant is never listed as identical; it's listed as similar where its major files are.
- **Population:** `payload_sig_flags` is a tracked field, generation 1. `sig:<16 hex>` names both fields in `Node::population_fields`, so a search reports itself partial while either is filling. `sig:<info hash>` names `payload_sig` only.

## Upgrading
- **Schema v9 is a version bump, so upgrading rebuilds the search index in the background** (§8). Upgrading from 0.5 does this while the v8 index serves, as every earlier bump did. No other search-schema change is open or planned before 1.0 (checked 2026-12-19: no open PR touches `schema.rs` or `population.rs`), so this is the one rebuild.
- **While v8 serves, a signature change can't rely on the index.** The put-aside (`FiltersApi::sig_aside`) uses the index only when both `payload_sig` and `payload_sig_flags` are Ready. Otherwise the store sets the core gate (#1567's rule for an index that doesn't carry its signatures yet), and nothing that may match is served until the core re-judge reaches it.
- **G-rebuild-50M on testerbox measures the real 50M rebuild, and it'll include v9.**

## Cost
- **Measured at 1M** (`SIG_VARIANTS_N=1000000 cargo test --release -p lodestar-search --test sig_variants -- --ignored --nocapture`, `indexing_cost_of_the_flags_variant`).
  - The test builds a store of 1M torrents with three content files each, and indexes it from scratch twice: with no torrent whose variants differ, and with every one differing (the worst case).
  - It ran on a 4-core Intel Xeon @ 2.10 GHz, release build, on 2026-12-19.

  | Torrents whose variants differ | Indexing (s) | Torrent index (B/torrent) | `payload_sig_flags` (bytes) | `sig:` p50 / p99 (ms) |
  |---|---|---|---|---|
  | none | 132.0 | 141.3 | 75 | 0.139 / 0.288 |
  | all (worst case) | 133.4 | 157.8 | 19,392,750 | 0.143 / 0.516 |

- **Size:** with no differing torrent, the field costs nothing (75 bytes in all). In the worst case it costs about 19.4 B per differing torrent (16.5 B/torrent of live index in all). That's well inside the torrent index's 560 B/torrent budget (`bench/src/bin/size-report.rs`, `INDEX_BUDGET`).
- **The realistic share:** expected small. The synthetic benchmark corpus (`bench/src/synth.rs`) has none.
- **Indexing time:** about 1% more in the worst case (133.4 s against 132.0 s at 1M), within run-to-run noise. The rebuild itself is the existing one: v9 re-indexes every torrent once, as every earlier bump did. X-rebuild-scale-mem measured that path at 177–490 s to the swap at 1M, by fixture and load.
- **Projected to 50M** (linear, as the rebuild is per torrent): `payload_sig_flags` at most about 0.97 GB (19.4 B × 50M, every torrent differing) and near 0 for a realistic library. The rebuild takes the time a v8 rebuild takes: G-rebuild-50M measures it on testerbox, with v9.
- **`sig:` latency:** a two-term query, p99 0.29–0.52 ms at 1M, far below §3's 30 ms for a keyword search.

## Tests
- `crates/search/tests/sig_variants.rs`:
  - `a_signature_finds_a_torrent_by_either_variant`: `sig:` by either variant, negated too;
  - `the_flags_variant_is_written_only_where_it_differs`: honoured padding writes no term, and neither do matching variants;
  - `same_payload_as_a_torrent_reads_its_own_signature_only`;
  - `a_signature_ranks_its_own_holders_first`: the ranking above;
  - `query_payload_sig_narrows_to_its_own_signature`: exactly the `payload_sig` holders, narrowed further by its node;
  - `indexing_cost_of_the_flags_variant` (ignored: the measurement above).
- `crates/api/tests/sig_variants.rs`:
  - `a_signature_change_puts_aside_a_match_by_either_variant`: a report puts aside, at the change, a stored torrent whose flags' variant is the reported signature, and it's held once judged;
  - `an_index_without_the_flags_variant_gates_the_core`;
  - `a_payload_exception_finds_its_torrent_past_flags_variants`: 16 torrents that hold the signature only as their flags' variant, rare beside 200 that hold it, don't fill the payload check's window;
  - `siblings::identical_clones_are_confirmed_by_their_own_files`: through the router, the identical-clones group, the similar-payloads group and `sig:`;
  - `siblings::flags_variants_take_no_place_among_identical_clones`: the same with the identical-clones group's window (200 beside 400 copies);
  - `siblings::withheld_clones_take_no_place_among_identical_clones`: 400 hidden copies don't fill that window.
- Updated for v9:
  - `crates/search/src/schema.rs` (the field's options);
  - `population.rs` (the tracked fields);
  - `query.rs` (`population_fields`);
  - `crates/search/tests/payload_sig.rs` (the fields a `sig:` names);
  - `crates/search/tests/rebuild.rs` (v5 and v7 indexes rebuilt to v9: an older index serving lacks the field, and it's Ready after the swap).
- **Each rule was undone once to show its test fails:**
  - `sig:` reading `payload_sig` only fails `a_signature_finds_a_torrent_by_either_variant` and the put-aside test;
  - writing the variant even where it's the same fails `the_flags_variant_is_written_only_where_it_differs`;
  - the put-aside checking `payload_sig` alone fails `an_index_without_the_flags_variant_gates_the_core`;
  - the two window readers searching through `sig:` fail both window tests (a rarer term ranks first, so the variants fill the window);
  - `query_payload_sig` combining its clauses with `Should` fails `query_payload_sig_narrows_to_its_own_signature`;
  - the identical-clones group searching without `shown(…)` fails `siblings::withheld_clones_take_no_place_among_identical_clones`;
  - the flags' variant scoring above `payload_sig` fails `a_signature_ranks_its_own_holders_first`.
