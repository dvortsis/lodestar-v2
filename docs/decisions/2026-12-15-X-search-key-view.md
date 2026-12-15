# X-search-key-view decisions

Refines `docs/decisions/2026-12-14-X-apisec01-fix.md` (#1485): a Search API key's view now comes from the index itself. Imports come back for a key, and `sig:` by info hash works for a key again. A key's hits and detail omit `id` and `score`, `explain` is refused for a key, and a key's `source` facet counts public sources only. Applies §18.6, §18.7 and §20.3; the population contract is `docs/decisions/2026-11-04-SB-6.md`.

## The index term (`crates/search/src/doc.rs`, `population.rs`)
- **A remote worker's find the coordinator never hashed gets an index-only term, `flag:remote_unverified`** (`doc::REMOTE_UNVERIFIED_TERM`). It's written for a row with `flags::REMOTE_UNVERIFIED`, in the same way as `ambiguous`. *Why:* `stored_verified` reads such a row as `imported`, so until now the index couldn't tell it from an import, and #1485 had to leave every import out of a key's view.
  - It isn't one of `flag_names`. The detail's `flags`, the filter matcher and the API schema don't change, and the query language has no `remote_unverified:` field. A posted AST can name the flag, and a session that does sees what it asks for; until the `verified` walk completes, a positive `flag:remote_unverified` also matches every import (the fallback below).
- **`verified` generation 3 → 4.** The generation covers the new term: a document is rebuilt whole, and the term is part of the verified tier. Every existing index walks once (SB-6), and a new index is complete at once.
  - **Upgrade cost:** the walk rewrites every torrent's document once, at the live indexer's rate, in bounded batches that leave new torrents within their 5 s budget (SB-6). Search keeps serving throughout. `cargo run --release -p lodestar-bench --bin size-report -- --torrents 50000` (one cloud container, 2026-12-15, its `throughput` line) measured indexing at 2,465 torrents/s. A walk re-reads and re-adds each torrent the same way, so about 7 minutes of indexer time per million torrents while the crawl is idle, and up to about an hour per million while it's busy (the walk gets at least an eighth of each step). Rough: the bench builds documents only and doesn't time a walk's deletes.

## The key's view (`crates/api/src/search.rs`, `crates/search/src/compile.rs`, `index.rs`)
- **A key's visibility clauses are `hidden:no`, `private:no`, `private_source:no`, no `flag:remote_unverified`, `verified:yes,imported` and `-type:adult`.** This is Torznab's view of a key (`docs/decisions/2026-11-11-TZ-0.md`): imports are shown again, and a remote worker's unhashed find still isn't. They're visibility clauses, so no facet strips them, and hits, totals, facets and counts are exact under them.
- **The term is trusted only where the index records `verified` at generation 4 or later (`doc::REMOTE_TERM_GENERATION`) and the field is complete in the snapshot searched** (`SearchIndex::remote_terms_ready`, `Cx::remote_terms`, decided like the bucket terms' `@buckets`, and part of the compiled query's cache key as `@remote`). An older index serving read-only during a rebuild reports the generation it recorded, never reconciled, so it never trusts the term. Otherwise `flag:remote_unverified` also matches every `verified:imported` document, and a key's negation of it leaves out every import; imports return once the snapshot has the walk complete. Documents the walk hasn't reached carry what the older generation wrote (below). A lease taken mid-walk keeps the closed view for its later pages.
- **What a key sees is exact once the index is fully populated, and served rows are always checked on the stored row** (runner's call, 2026-12-15). On an upgraded install, until the walk completes, a document the walk hasn't reached carries what the older generation wrote. `withheld_from_key` stays as the second guard: a row with any privacy bit (`REMOTE_UNVERIFIED` is one), filter-hidden, Adult by its stored class, or unverified, is never served, whatever the index says.
- **`sig:` by info hash resolves within the key's view.** `visibility_clause` now also recognises `private:no`, `private_source:no` and no `flag:remote_unverified`, so the reference torrent must pass the key's clauses (`SamePayload.visible`). A withheld torrent's hash answers like an unknown one: nothing. The `key_sig_reference` refusal is gone, and the 400 descriptions of `GET /search` and `GET /facets` no longer name it. *Why:* #1485 refused it only because the index resolved the reference under the session's clauses. A session writing the same clauses itself asks for the same thing, so its reference is held to them too.
- **`withheld_from_key` shows imports.** It refuses anything a key's view leaves out, which no longer includes `verified:imported`.

## Ids, scores, explain and the source facet (runner's rulings, 2026-12-15)
- **A key's hits carry no `id` or `score`, and a key's detail no `id`.** `SearchHit.id`, `SearchHit.score` and `TorrentDetail.id` become optional: present, never null, for a session; left out for a key. *Why:* a key's view bounds what it can read about the index. `score` is left out rather than 0, so no integration sorts on a constant. The order of a key's results stays as ranked. A key's paging cursor is covered by a follow-up slice.
- **`explain` is refused for a key** (`400 key_explain`, one fixed answer, checked before any other `explain` rule). `GET /search`'s 400 description names it.
- **A key's `source` facet counts its public sources only** (`FacetParams::sources`, the same public list `key_source` uses, `search::public_sources`). Any other source is neither listed nor counted in `other` or `distinct`: a key's source facet counts public sources only. The session's counts are unchanged. The list is part of the facet cache's key, which prints the parameters.
- **A key's negated `source:` stays within its view** and needs no change: `-source:<public id>` runs under the key's visibility clauses like any query. A negated id that isn't public gets the same `key_source` refusal as a positive one.
- **Runner grants** beyond the brief's owns: `crates/api/src/torrents.rs`, `crates/api/src/dto/search.rs`, `crates/api/src/dto/torrents.rs`, `crates/api/src/facets.rs`, `crates/api/tests/{search_keys,openapi,provenance}.rs`, and the regenerated `openapi.json` and `schema.d.ts`. `npm run check` and `vitest` pass on the optional fields with no web change.

## Flags (§2.19)
- (e) of #1485 is lifted: a key's view includes imports again, as Torznab's does.
- (d) of #1485 is lifted: a key can search `sig:` by info hash, resolved within its view.
- A session's own top-level `private:no`, `private_source:no` or `-flag:remote_unverified` now also bounds its `sig:<info hash>` reference, as `hidden:no` already did: `sig:<private hash> private:no` finds nothing where it found the public torrents sharing that payload.
- While an existing index walks its `verified` generation after the upgrade, a key's view leaves out imports, as it did before this change.
- A key's hits and detail no longer carry `id`, its hits no `score`, and `explain` is refused for a key. An integration that read them gets them no more.
- A key's `source` facet counts public sources only.

## Tests
- `crates/search/src/index.rs` `the_remote_term_fails_closed_until_the_snapshot_has_it_complete`: the term is written for the remote row only; complete at an older generation, before and during the walk a key-shaped query leaves out the import and the remote row; once the walk is done the import is back; a snapshot from before completion stays closed and is cached apart.
- `crates/api/tests/search_keys.rs`:
  - `a_key_sees_imports`: hits, totals, the Verified facet, detail and files.
  - `a_keys_sig_reference_resolves_within_its_view` replaces `a_key_cannot_probe_by_info_hash`: a withheld hash answers like an unknown one, and a visible one finds only the visible torrents sharing its payload.
  - `a_key_counts_no_remote_unverified_row` gains `verified:imported` and `sig:` probes.
  - The library gains an import, and the other tests now expect it to be shown.
  - `a_key_gets_no_ids_scores_or_explain`: hits and detail without `id`, hits without `score`, one `key_explain` answer whatever else is asked; the session keeps all three.
- `crates/search/src/index.rs` `a_read_only_index_from_before_the_remote_term_fails_closed`: a read-only index recording an older `verified` generation reads `Ready`, yet a key-shaped query leaves out the import there.
- `crates/search/src/facets/tests.rs` `a_source_allow_list_bounds_every_source_count`.
- `crates/api/tests/provenance.rs`:
  - `a_key_sees_an_import` replaces `a_key_never_sees_an_import`, and checks that the remote worker's find stays out.
  - `a_keys_source_facet_counts_public_sources`.
  - `a_keys_negated_source_stays_in_its_view`.
- `crates/api/tests/openapi.rs` `nullability_follows_the_field_contract`: `SearchHit.id`, `SearchHit.score` and `TorrentDetail.id` may be absent, never null.
- **Mutations**, each failing a named test:
  - no term written;
  - the fallback off;
  - the recorded-generation check dropped;
  - the key's flag clause dropped;
  - the `visibility_clause` flags dropped;
  - `withheld_from_key`'s privacy check dropped;
  - the hit's or the detail's `id` kept for a key;
  - the `key_explain` refusal dropped;
  - the source allow list dropped.
