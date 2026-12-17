# X-crfix-api-keys: Code review: APISEC-01 and APIFEAT-05 fixes (important, API keys and collections)

Runner brief, 2026-12-17. Opus, core: API key scopes and the collections API's cost under load. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). Slot 2. The runner sends each finding's text by message.

- **Branch:** `slice/X-crfix-api-keys` from current main. **PR title:** `X-crfix-api-keys: Code review: APISEC-01 and APIFEAT-05 fixes (API keys and collections)`.
- **Owns:**
  - `crates/api/src/facets.rs`, `crates/api/src/keys.rs`, `crates/api/src/search.rs`, `crates/api/src/torrents.rs`, `crates/api/src/collections.rs`, `crates/api/tests/**`;
  - `crates/store/src/collections.rs`;
  - `web/src/lib/features/settings/security/**`, `web/src/lib/api/openapi.json`, `web/src/lib/api/schema.d.ts`;
  - `docs/decisions/*-X-crfix-api-keys.md`.
  - Anything else goes to the runner first. Another slice is working in `crates/store/**` (importers), so keep store edits to `collections.rs` and any migration file the runner grants.
- **Spec:** `runner/standards.md` (§4 and §5), `docs/architecture.md` §3 (latency budgets), `docs/decisions/2026-10-23-B12.md` (key scopes), `crates/api/README.md` (opting a route in to keys), `docs/ui-glossary.md`.

## Scope
1. **APISEC-01 (important):** the "Search API" key scope reaches no route. Either opt the read-only search routes in with Torznab's privacy rules (`GET /search`, `/parse`, `GET /facets`, `/torrents/{hash}`, `/torrents/{hash}/files`), or remove the scope from the UI and DTO until it does something. Propose which at step 0, with the privacy rules a key-authenticated request gets (hidden and held items, adult context, and so on).
2. **APIFEAT-05 (important):** collections have no size or count cap, and every list and page checks every entry under the shared store lock.
   - Cap the number of collections and the entries per collection in the store.
   - Count visible entries with one SQL join.
   - Page `get_one` by position, with a counted total.
   - The caps are a §2.26 call: propose numbers at step 0, in line with saved searches and class rules (1,000 each).

## Step 0
Confirm both findings still hold on main. Then reply to the runner with:
- the choice for item 1 and its privacy rules;
- the caps and the query shape for item 2, with measured timings at a large collection;
- the API and OpenAPI changes, any UI strings, and the file list.

Wait for the go.

## Rules
- No fixed sleeps: condition waits need deadlines of at least 10 s.
- Regenerate openapi.json and schema.d.ts with the repo's tooling, never by hand.
- For web changes, run `npm run check`, `npx vitest run`, `npm run build` and `npm run size:ci`.
- Run `/security-review` and a fresh second read before ready.
- Follow `.claude/skills/steward/SKILL.md`. Message the runner `ready <PR> <full sha>`; the runner merges.
