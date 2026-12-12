# X-search-pattern-refused-message (builder brief, 2026-12-12)

**Slice:** X-search-pattern-refused-message, follow-up from #1419 (the guide had to describe a generic error). Helper slice, Opus worker. Fresh Opus review.
**Branch:** `slice/X-search-pattern-refused-message` from current `main`.
**PR title (exact):** `X-search-pattern-refused-message: Search says when a pattern search needs the trigram index`
**Owns:** the Search results error mapping (`ResultsPanel` and its `errorText` logic, find the files in step 0), the Search feature's en/zh messages, their tests, `docs/user/05-use-lodestar.md` (the one sentence that describes the refused search's message), and this slice's own `runner/slices.yaml` entry and `runner/dashboard.yaml` placement rule (steward §1 step 4; `cd tools/status-connector && npm test`).

## Problem
With `search.trigram` off, a pattern search is refused by the API with a message naming the setting (crates/api search.rs `REGEX_OFF_MESSAGE`), but the Search screen shows the generic "Lodestar couldn't run this search. Change the query, then try again."

## Do
1. Step 0: how the API marks this refusal (status, problem `type`/code). Match on a stable code, never on the English message text. If the API has no stable code for it, stop and report (adding one is a server change outside this slice).
2. Show a specific message in plain words (en and zh): pattern searches are turned off in Settings → Search & ranking (Advanced → Trigram index), and other searches still work. Use the app's own labels (check the settings en.json). Status role and icon as the existing error banner does.
3. Vitest cases that fail on main; size:ci within limits (report the delta; no raise unless needed, and then say why); update the one guide sentence to match.
4. Web set: npm run check, npx vitest run, npm run build, npm run size:ci, and Playwright for any touched e2e spec.

## Runner grant after step 0 (2026-12-12T06:10Z)
§2.26 size call: 'Search results (lazy)' 45,286 -> 45,489 B (+203 B, en and zh message) is granted. `web/.size-limit.mjs` joins owns for that one entry, with the comment step 0 proposed. Record it in a decisions file (docs/decisions/2026-12-12-X-search-pattern-refused-message.md, also owned).
