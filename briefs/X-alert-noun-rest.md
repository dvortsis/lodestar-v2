# X-alert-noun-rest (builder brief, 2026-12-09)

**Slice:** X-alert-noun-rest (runner/slices.yaml). Opus core (crates/api handles untrusted input). Fresh Opus review.
**Branch:** `slice/X-alert-noun-rest` from current `main`.
**PR title (exact):** `X-alert-noun-rest: Alert as the one noun in the API's errors, the OpenAPI text, the alert routing setting, code comments and the user docs`
**Owns:** exactly the slices.yaml entry's owns list, plus `docs/operations.md` if it still says the retired noun (two places per #1381's list); name the decisions file `docs/decisions/2026-12-09-X-alert-noun-rest.md`.

## Source
`docs/decisions/2026-12-09-X-alert-noun-text.md` (#1381, merged): its "Follow-ups left" list is this slice's checklist. `docs/ui-glossary.md` sets "alert" as the one noun.

## Do
1. Wording only: user-visible error text, OpenAPI summaries and descriptions (handler and DTO doc comments, the `library` tag), the `route_alerts` settings text, code and doc comments, and the user docs in owns. Event ids, error codes, field names, API paths (`/saved-searches/…`) and the saved_search schema stay exactly as they are.
2. Regenerate `web/src/lib/api/openapi.json` and `schema.d.ts` the way CI's "openapi.json drift" job expects (find the generator in the repo; don't hand-edit). Update the goldens in owns.
3. `docs/query-language.md` must match the `search.percolate_regex_stopped` event's current text. User docs follow the `user-docs` skill (.claude/skills/user-docs/SKILL.md).
4. If a file outside owns still says the retired noun in user-visible text, list it in the report; don't edit it.
5. No size-limit raise; if a web size entry goes over, stop and return the numbers.
