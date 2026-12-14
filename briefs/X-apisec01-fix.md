# X-apisec01-fix: the Search API key scope (APISEC-01)

Runner brief, 2026-12-14. Runner records r54 sliced it (`runner/slices.yaml`). Opus, core. Fresh Opus review plus /security-review before merge. It gates G-v1-security and R-v1-cut.

- **Who decided:** the runner, building on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots").
- **Branch:** `slice/X-apisec01-fix` from current `main`.
- **PR title (exact):** `X-apisec01-fix: Code review: APISEC-01 fix, the Search API key scope (important, API)`
- **Owns:** `crates/api/**`, `web/src/lib/features/settings/**`, `web/.size-limit.mjs`, `web/src/lib/api/openapi.json`, `web/src/lib/api/schema.d.ts`, `docs/decisions/*-X-apisec01-fix.md`. Ask the runner for anything else.

## The finding (from the code review; not held)
APISEC-01, important, API.
- `scope::SEARCH` (`crates/api/src/keys.rs`, around lines 50-60) is documented as "the JSON search API, read-only (`/search`, `/parse`, `/facets`, torrent detail), for integrations".
- The Security screen offers it ticked by default (`web/src/lib/features/settings/security/Keys.svelte`, around lines 27-32).
- No route takes it: `key_or_session` wraps only `/torznab/api` and `/feeds/{id}`. Search, facets, parse and torrent detail are behind `auth::protected`, which is session only.
- The test `keys_reach_no_existing_route` (`crates/api/tests/openapi.rs`, around lines 345-451) pins this: a key with every scope gets `401 login_required` everywhere but the feed.
- So a user who makes a key with the default "Search API" scope and calls `GET /api/v1/search?q=x` with `X-Api-Key` gets `401 login_required`. Nothing tells them the scope does nothing.
- `docs/decisions/2026-10-23-B12.md` defines the scope. `crates/api/README.md` (around line 93) tells authors how to opt a route in.

## Choices (step 0 picks one, and the runner rules)
- **A. Serve the scope.** The read-only routes take it: `GET /search`, `/parse`, `GET /facets`, `/torrents/{hash}`, `/torrents/{hash}/files`. They apply the same privacy rules Torznab applies to a key: what a key may see of private sources, hidden items and the content filters' adult and child-safety rules. Rate limits match a key's existing bucket. The OpenAPI document lists the key scheme on those routes.
- **B. Remove the scope until it does something.** It goes from the UI, the DTO and the docs. Existing keys that carry it keep working for their other scopes.
- The runner leans to A, if the privacy rules carry over cleanly. Tell me at step 0 what Torznab applies and whether the search routes can reuse it. If they can't without new design, recommend B.

## Do
1. **Step 0:** check the finding on current main. Recommend A or B with the files, the tests, the §2.19 flags (anything a user notices) and a line estimate. Message the runner and wait for `go`.
2. **Tests:**
   - a key with the scope reaches each route it should, and nothing more;
   - a key without the scope gets the existing refusal;
   - the privacy rules hold for a key exactly as for Torznab;
   - update `keys_reach_no_existing_route` to the new truth, with a neutral name.
   - No fixed sleeps.
3. **Checks:** `cargo fmt --check`, `cargo clippy --workspace --all-targets -- -D warnings`, and the api and lodestar tests. If the schema changes, regenerate `openapi.json` and `schema.d.ts` and run the web checks (`npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`).
4. **Decisions file:** `docs/decisions/2026-12-1x-X-apisec01-fix.md`.

## Rules
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`. The runner merges.
- One PR, under 1,500 changed lines.
