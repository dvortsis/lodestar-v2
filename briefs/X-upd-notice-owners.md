# X-upd-notice-owners (builder brief, 2026-12-11)

**Slice:** X-upd-notice-owners (read its runner/slices.yaml entry on main). Web. Fresh Opus review.
**Branch:** `slice/X-upd-notice-owners` from current `main`.
**PR title (exact):** `X-upd-notice-owners: Updates: the notice for a Windows update refused with owners_unconfirmed says what to do`
**Owns:** `web/src/lib/features/settings/updates/**`, `docs/decisions/2026-12-11-X-upd-notice-owners.md`, its own tests. Any API change goes to the builder first (step 0).

## Source
Runner records r29; X-sec-S5-11-12 (#1211) on main introduced the `owners_unconfirmed` refusal — read its decisions file and the server code that returns it to learn exactly what the user must do to fix it (don't invent steps). Audience per docs/owner-decisions.md §2.14: plain words, the safe choice, en and zh.

## Do
1. The Updates screen names the refusal in plain words with its next step, en and zh, accessible (status text, not colour alone).
2. Unit tests that fail on main.
3. `npm run size:ci` with no limit changed; else stop with exact bytes (step 0).
4. No Chromium here; leave Playwright to CI.
