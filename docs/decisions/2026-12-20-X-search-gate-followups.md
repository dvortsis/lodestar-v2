# X-search-gate-followups decisions

The follow-ups that #1301's review named (SEARCH-05 part 2, runner records r41):
- Facets, suggestions, the hidden count, Related and a classification rule's re-queue share the search slots.
- Discover's `search_busy` reply carries `Retry-After`.
- The fuzzy scorer's walk stops when its request does.

Owns:
- `crates/api/src/facets.rs`, `suggest.rs`, `discover.rs` and `search.rs` (the search gate and the hidden count);
- `crates/api/src/compare.rs`, the Related route only (runner grant);
- `crates/api/src/filters.rs`, `add_class_rule` and `remove_class_rule` only (runner grant);
- `crates/search/src/suggest/` ("did you mean");
- `crates/api/tests/api.rs`, `compare.rs` and `filters.rs`;
- `web/src/lib/api/openapi.json` and `schema.d.ts`, regenerated;
- this file.

## The search slots
- **Every route that runs a search query on a request takes a slot** from the shared `SearchGate` (SEARCH-05), through `search::guarded`, and holds it until its work stops:
  - `/search`, Torznab, export and live-query registration;
  - `GET` and `POST /facets`;
  - `GET /suggest`;
  - `POST /search/hidden`;
  - `GET /discover` (its Newest is a search);
  - `GET /torrents/{hash}/siblings` (Related);
  - `POST /classify/rules` and `POST /classify/rules/remove` (the re-queue of the torrents the rule matches).
- **How a slot works:**
  - Plain queries take a slot as well, as on `/search`.
  - Each route keeps its own budget, counted from when it gets its slot: facets 5 s, suggestions 2 s, the hidden count 20 ms, Discover a search's 10 s.
  - Related has a search's 10 s, from the gate.
  - A request that gets no slot within its wait answers `503 search_busy` with `Retry-After: 2`. Nothing queues without a bound.
- **Adding or removing a classification rule takes its slot before the store changes,** so a busy answer adds or removes nothing.
  - Removal takes a slot like add.
  - Its re-queue stops only at the server's shutdown. A stopped re-queue stays pending and is redone at the next start (`FiltersApi::resume_requeues`).
  - The rule is stored, and the store marked, in one go: a client that goes away doesn't stop it.
  - The slot is held across the filters' store lock.
  - Without a search index there's no re-queue search, and no slot.
- **Suggestions wait less:** `suggest::SLOT_WAIT` is 250 ms, against a search's 2 s. The runner approved it (`docs/owner-decisions.md` §2.26).
  - The next keystroke asks again, so typing never waits 2 s for a slot. 250 ms is about two of the bar's 120 ms debounces.
  - The bench baseline at 200k torrents (median p95): plain word facets 1.92 ms, a cold browse 5.55 ms, a regex search 10.3 ms. Suggestions aim at 15 ms (§3).
  - So a plain query holds a slot only briefly, and one gate for every route costs little.
- **Discover uses the gate the router sets,** as `/search` does.
- **No slot needed:**
  - `core_gate`, which is one store read;
  - `/search/state`, which reads index stats;
  - the Filters overview's payload lookups: at most 256 exact `sig:` lookups, best effort, so the screen never depends on the search index.
- **Filter preview and apply** run their searches under the filter's own assessment slots (4 at once, with a bounded wait).
- **Separate from the slots:**
  - live and saved-search percolation, which has its own budget;
  - the regex verify permits;
  - per-client lease fairness.
- **The UI handles a busy answer:**
  - A suggestion that fails shows no suggestions.
  - A hidden count that fails shows nothing.
  - Facets show their "Couldn't load the filters" banner with Retry.
  - There's no web change.
- **OpenAPI:** the eight operations list their `503` codes, with `Retry-After` on `search_busy`.

## The fuzzy scorer stops on time
- **The "did you mean" automaton checks the request's token every 1,024 steps.** It walks a segment's term dictionary within 1 or 2 edits of a rare word.
  - The first look that finds the token stopped halts the automaton for good: from then on no state matches or continues, those already on the walk's stack included. So the walk ends there instead of at the dictionary's end or the 4,096-term cap.
  - Its caller then checks the token, so a walk cut short is never read as the full terms.
