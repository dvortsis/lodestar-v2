# X-alert-noun: Alert as the one noun in the UI

Runner brief, 2026-12-05. Sonnet helper (UI, pattern-following work). The runner reviews and tests the result before merge.

- **Branch:** `slice/X-alert-noun` from current main. **PR title:** `X-alert-noun: Alert as the one noun in the UI: Create alert everywhere, create from a search with a preview, a toast, a notifications link`.
- **Owns:** `web/src/lib/features/alerts/**`, `web/src/lib/features/search/messages/**` (including the `search_toolbar_save*` keys: change their labels only), this slice's own e2e specs, `docs/decisions/*-X-alert-noun.md`. Anything else (another feature's messages, the search toolbar component, size limits, `docs/ui-glossary.md`) is granted at step 0.
- **Never beside** X-zero-rescue, RX-2 or X-units-typed (they edit the same en and zh message files). None of them is running now. X-dra-search-toolbar (the design review's search toolbar fixes) follows this slice for its strings.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## What to build
From the 2026-11-13 UI review (`docs/review/2026-11-13-ui-ux/04-plan-and-flow-review-moderate-user.md`, rows U17 to U20; placed by `docs/decisions/2026-11-14-runner-ui-review-placement.md`):
- **U17 (owner-accepted, `docs/owner-decisions.md` §2.69 item 17.7):** one noun, "alert". "Create alert" everywhere the UI now says "Save search" or "New alert". `docs/ui-glossary.md` is the contract for the word; check it already says this (X-ui-plan-r5) and change it only if it doesn't.
- **U18:** "New alert" on the Alerts page must not open an empty Query field with no preview. Take the review's first option unless step 0 shows a reason not to: open Search with a "Create alert from this search" bar.
- **U19:** after creating an alert from Search, a toast: "Alert created · View" (View goes to the alert).
- **U20:** "Get these on your phone: set up notifications", linking to Settings → Notifications. **It ships hidden** until notifications actually send: X-crfix-integrations (#1329) labels the channels "(not active yet)", and delivery is X-notify-dispatch, not built yet. Build it behind a single flag that slice can flip, with a test that it doesn't render now.
- **DR-a-18 (polish, from the M8-DR-a design review, `docs/review/v1/early/findings.md`):** at 320 px the alert detail header wraps loosely ("3 new", the channel chip and the Active switch on one row, then Delete alone two rows lower). Put Active and Delete together in one action row under the query.
- The same words in notifications, the digest, RSS and /status are X-alert-noun-text (Opus, later). Don't touch `crates/`.

## Step 0
Send the runner:
- Every place the UI says "Save search", "Saved search" or "New alert" today (file:line, en and zh), and what each becomes.
- The plan for U18 (the bar on Search: when it shows, what it saves, the query preview and match count it shows) and U19's toast.
- How U20 stays hidden, and its test.
- The files you expect to change, any owns you need granted, an estimate of changed lines, and the tests (vitest and e2e; each must fail without its change). Say which size-limit entries may move.
Wait for the runner's go.

## Rules
- Owner UI rules in CLAUDE.md: tokens only (no hex), the §10.2 spacing ramp, Atkinson Hyperlegible fonts, `docs/ui-glossary.md` words. en and zh both.
- Size limits: trim first. A raise to measured + ≤32 B needs the runner's grant, with a comment naming this slice and the measured bytes.
- No fixed sleeps in tests; condition waits use deadlines of at least 10 s.
- Before pushing: `npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`, and `npx playwright test` for the specs you touch (`PW_CHROMIUM_PATH=/opt/pw-browsers/chromium`; never `playwright install`).
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7).
- Write branch names out in full when pushing (`git push -u origin slice/X-alert-noun`).
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.
