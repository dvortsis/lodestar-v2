# X-search-key-cursor decisions

The follow-up `docs/decisions/2026-12-15-X-search-key-view.md` (#1495) named: a Search API key's paging cursor holds only what the key's view allows. A session's cursor keeps its layout. Applies §7 and §8 ("Stable pagination").

## A key's cursor (`crates/search/src/cursor.rs`, `lease.rs`, `crates/api/src/search.rs`)
- **A key's `next_cursor` is a `KeyCursor`, cursor version 3: the lease, the search's fingerprint and a 128-bit step, nothing else** (41 bytes, sealed as every cursor is: the process epoch and the HMAC tag). Where the next page starts, and how many rows came before it, is a `Mark` kept on the server in the lease's slot under that step (`Leases::remember`, `Leases::insert_remembering` for a first page, `Leases::recall`).
- **A step is drawn from a CSPRNG** (`rand::rng()`, which the API crate already uses for the cursor keys) by the API and handed to the lease, so no dependency is added to `crates/search`. The seal covers it too. *Why:* the brief preferred state the lease already keeps over a new dependency, and the lease map already holds per-client state.
- **A session's cursor is the full cursor, versions 1 and 2,** in the layout those versions define.
- **Each view opens only its own form** (`open_cursor`, `public`): a key's request reads only a version 3 cursor, any other only a version 1 or 2 one, even under a valid seal. The fingerprint still names the view, so a key's cursor can't continue a session's search, nor the other way round.
- **Refusals** (runner's ruling, 2026-12-15): the wrong form for the view, a tampered seal or another search's cursor is `400 bad_cursor`. Another client's cursor, a step its lease doesn't keep, an unknown step or an expired lease is `410 cursor_expired`, as a session's expired or foreign cursor is.
- **`/facets` takes a key's cursor as its `lease`** and reads its lease only while the lease keeps its step, with the same checks and answers as `/search`.
- **A collapsed key's cursor continues only a collapsed request**, and an ungrouped one an ungrouped one, as for a session: the check reads the step's mark from the lease.

## Bounds
- **A page read again keeps no new step** (runner, 2026-12-15): a mark equal to one the lease keeps gets that step back, so the cursor for the next page is the same one, and reading a page any number of times uses up nothing.
- **A lease keeps 64 steps** (`STEPS_PER_LEASE`), the most recently used: a step is used when it's kept, given out again or read. Past 64 the least recently used goes and its cursor reads as expired. Steps live and expire with their lease (10 minutes after its last use, an hour at most).
- **A step is 64 bytes** (`size_of::<(StepId, Mark)>()`, asserted in `a_lease_keeps_its_most_recently_used_steps`), so at most 4 KiB a lease. **The existing lease caps bound the total:** 64 leases per client make at most 256 KiB per key, and 1,024 leases in all at most 4 MiB, beside the leases themselves.

## Grants
- `crates/api/src/facets.rs` (runner, 2026-12-15): `open_cursor` takes the view and returns either form, and facets reads the lease from it.
- `crates/search/src/lib.rs` (runner, 2026-12-15): the re-export line gains `KeyCursor`, `Mark` and `StepId`, since `cursor` is a private module.
- No OpenAPI or schema change: a cursor stays an opaque string.

## Flags (§2.19)
- A key that sends a version 1 or 2 cursor gets `400 bad_cursor` and starts its search again.

## Tests
- `crates/search/src/cursor.rs`: `key_cursors_round_trip_and_hold_nothing_else` (exactly version, lease, fingerprint and step; truncated or extended refused; never read as a full cursor), `a_full_cursor_never_reads_as_a_key_cursor`, `any_bytes_parse_as_a_key_cursor_only_if_canonical`; the version 1 and 2 tests are unchanged.
- `crates/search/src/lease/tests.rs`: `steps_are_kept_in_their_lease_for_its_client_only` (another client, an unknown step or lease, another lease's step, and expiry with the lease), `a_lease_keeps_its_most_recently_used_steps`, `a_page_read_again_keeps_its_step` (a page read 192 times keeps one step for the next page, and the step read stays).
- `crates/api/src/search.rs` `each_view_opens_only_its_own_form_of_cursor`.
- `crates/api/tests/search_keys.rs`:
  - `a_key_pages_through_the_same_rows_as_one_page`: relevance, size and both discovered orders, and collapsed, at page sizes 1 to 4, against one large page; a cursor read again gives the same page; a session's paging too.
  - `a_keys_cursor_is_opaque`: every key cursor's body is exactly version, lease, fingerprint and step, with the same lease and fingerprint on every page and a new step each; the same search paged again gives cursors that share no 8-byte run with the first paging's beyond the fingerprint; nothing a session's cursor of the same search carries appears in it; a session's cursor is still a full one.
  - `a_keys_cursor_reads_on_only_while_kept_and_only_for_its_key`: another key's read is `cursor_expired` (search and facets); a session's cursor or a tampered one is `bad_cursor`; collapsed and ungrouped cursors continue only their own kind; one page read 70 times gives the same next cursor each time, and the cursor read still reads on, on search and facets.
  - `a_keys_cursor_goes_after_64_newer_pages`: over 70 torrents, paging 65 pages on from the first cursor makes it `cursor_expired` on search and facets; the newest reads on.
  - `a_cursor_is_only_for_the_view_that_made_it` is unchanged and passes.
- **Mutations**, each failing a named test:
  - a key given the full cursor: `a_keys_cursor_is_opaque` and the paging tests; with the form check also dropped, `a_keys_cursor_is_opaque` still fails;
  - the form check dropped: `each_view_opens_only_its_own_form_of_cursor`;
  - the lease's client check dropped: `steps_are_kept_in_their_lease_for_its_client_only`, `a_keys_cursor_reads_on_only_while_kept_and_only_for_its_key`;
  - the step cap dropped: `a_lease_keeps_its_most_recently_used_steps`, `a_keys_cursor_goes_after_64_newer_pages`;
  - an equal mark given a new step: `a_page_read_again_keeps_its_step`, `a_keys_cursor_reads_on_only_while_kept_and_only_for_its_key`;
  - a recalled step not made the most recently used: `a_lease_keeps_its_most_recently_used_steps`;
  - `/facets` reading a key's lease without its step: `a_keys_cursor_goes_after_64_newer_pages`;
  - the step id ignored on recall, or the lease's expiry ignored: `steps_are_kept_in_their_lease_for_its_client_only`.
