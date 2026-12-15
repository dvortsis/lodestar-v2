# X-torznab-key-view decisions (#1498)

Torznab's view of an API key matches the Search API key view (`docs/decisions/2026-12-15-X-search-key-view.md`, #1495; `docs/decisions/2026-12-15-X-search-key-cursor.md`, #1497). Applies §18.7 and §20.9; the Torznab decisions are `docs/decisions/2026-11-11-TZ-0.md`.

## The view (`crates/api/src/torznab.rs`, `crates/api/src/search.rs`)
- **Torznab's index query is `base_query` under the key view** (`Visibility { hidden: false, adult, public: true }`): the same visibility clauses a key's `/search` runs, so a Torznab answer's items and its `total` come from one set of clauses. *Why:* one definition of what a key may see, for both outputs that serve keys.
- **The key view's fallback applies as in search.** Where the index can't yet trust the remote term (`SearchIndex::remote_terms_ready` false, during the `verified` walk), the compiled query leaves out every import, for Torznab as for `/search`. The clauses compile identically, so the search crate's tests cover it: `the_remote_term_fails_closed_until_the_snapshot_has_it_complete` and `a_read_only_index_from_before_the_remote_term_fails_closed` (`crates/search/src/index.rs`).
- **Each served row is checked again on the stored row** (`excluded`): privacy bits, filter-hidden, and Adult by its stored class unless `torznab_adult` is on. A stored torrent reads as `verified:yes` or `imported` (`lodestar_search::stored_verified`), both in the view, so the stored check needs no `verified:` test.
- **Adult follows `torznab_adult`** (#1485's ruling, §20.9). `base_query` takes Adult from `v.adult` under the key view too; `Visibility::of` keeps a key's Search API request at `adult: false`, so a key's `/search` never shows Adult whatever the settings (`crates/api/tests/search_keys.rs` `a_key_never_sees_what_torznab_never_serves`, whose fixture has "Show adult content" on).
- **A Torznab item carries no row id and no score** (`guid` is the info hash, which a key's hits carry too); there is no explain, facet or source attribute; paging is `offset` and `total`, with no token.

## Grants (runner, 2026-12-15)
- `crates/api/src/search.rs`: `base_query` reads Adult from `v.adult`, and its and `Visibility.public`'s docs say who sets the key view. The grant to make `stored_verified` `pub(crate)` went unused: the check it would serve can't leave out a stored torrent (above).

## Flags (§2.19)
- **The key view applies to every Torznab caller, keys and sessions alike** (runner, 2026-12-15). Torznab has one view per output, matching its module docs.

## Tests
- `crates/api/tests/torznab.rs`:
  - `a_keys_torznab_answer_matches_its_search_api_view`: with rows outside the view in the fixture (private, private-source, a remote unhashed find, filter-hidden, Adult, an unverified claim) and an import, a key with both scopes gets the same total and the same torrents from Torznab and `/search` for the same words; with no words, everything the view holds; with `torznab_adult` on, Adult joins and nothing else changes.
  - `private_hidden_and_unverified_are_never_served`: the total counts the one visible torrent.
  - `stored_rows_decide_when_the_index_lags` gains a remote worker's find the coordinator never hashed, the oldest row, which a stale index finds and the stored check leaves out.
  - The fixture stores imports as `search_keys.rs`'s does.
- `crates/api/tests/search_keys.rs` `a_keys_cursor_is_opaque` (runner's grant, 2026-12-15, for this fix only): the comparison of two pagings skips every 8-byte window that overlaps the shared fingerprint, so a chance match of one byte beside it can't fail the test. Run 60 times locally, 60 passes.
- **Mutations**, each failing a named test:
  - Torznab's query under the session view (`public: false`): `a_keys_torznab_answer_matches_its_search_api_view`, `private_hidden_and_unverified_are_never_served`;
  - `base_query` leaving Adult out under the key view: `adult_follows_torznab_adult_not_search`, `a_keys_torznab_answer_matches_its_search_api_view`;
  - `excluded` without the remote bit (`PRIVATE | PRIVATE_SOURCE` only): `stored_rows_decide_when_the_index_lags`;
  - `Visibility::of` leaving Adult on for a key: `a_key_never_sees_what_torznab_never_serves` and four other `search_keys.rs` tests.
