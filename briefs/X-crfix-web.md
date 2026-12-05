# X-crfix-web: WEBCORE-03, WEBCORE-04 and WEBFEAT-04 fixes (important, web state, charts and logs)

Runner brief, 2026-12-05. Opus. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). All three are still there; the line numbers below are the review's and have moved. These findings aren't held, and the text below is the review's own.

- **Branch:** `slice/X-crfix-web`, from current main.
- **PR title:** `X-crfix-web: Code review: WEBCORE-03, WEBCORE-04 and WEBFEAT-04 fixes (important, web state, charts and logs)`.
- **Owns:** `web/src/lib/state/**`, `web/src/lib/charts/**`, `web/src/lib/features/logs/**`, `crates/api/src/logs/**`, `docs/decisions/*-X-crfix-web.md`. Anything else needs the runner's grant at step 0.
- **Spec:**
  - `docs/architecture.md` §10 (the UI plan, live events, Insights charts, the live log);
  - `docs/decisions/2026-10-23-B-log2.md` and `docs/decisions/2026-10-31-S-logs-1.md` (the log stream's resync design);
  - `docs/ui-glossary.md` for any user-visible text;
  - `runner/standards.md`.
- **Communication:** message the runner (`send_message`) for step 0, and send `ready <PR> <full sha>` when it's ready.

## Step 0
Send the runner:
1. **Confirm WEBCORE-04 on main.** It was rated "likely": give a failing test, or explain why it doesn't reproduce.
2. **The design for each finding:**
   - **WEBCORE-03:** when a rejected stream retries, and its backoff. A topic-set change, `visibilitychange` and `onSessionOk` are candidates.
   - **WEBCORE-04:** the untrack.
   - **WEBFEAT-04:** what each resync reason does.
     - `lagged` keeps the lines and the open stream, and shows the skipped count.
     - Which reasons reopen, and through what backoff.
     - What pause does.
     - The design reverses part of the S-logs-1 decision "A resync reloads from the ring". Say so in your decisions file.
3. **The tests:**
   - Each must fail without its change.
   - Use fake timers or condition waits with deadlines of at least 10 s. No fixed sleeps.
   - Add an e2e spec only if a unit test can't show the behaviour.
4. **Any server change** in `crates/api/src/logs/**`, and why it's needed.
5. **The size.** Expect well under 1,500 lines.

Wait for the runner's go.

## Rules
- **No user-visible regressions:** the status pill, live counts, settings sync and visibility invalidation keep working. Any new text follows the glossary and the moderate-user tone in §10.
- **Budgets:** `npm run size:ci` must stay inside the size limits.
- **No CPU load tests 06:00Z–15:00Z.**
- **Process:** follow `.claude/skills/steward/SKILL.md`. Run the `web/` checks in CLAUDE.md before you push. The runner merges.

## Findings (from the review)

#### WEBCORE-03 One 4xx answer from `/events` stops the stream for the life of the tab
- Severity: important
- Kind: correctness
- Confidence: confirmed (by reading; not run)
- Where: `web/src/lib/state/events.svelte.ts:77,159,193-195,271-297`
- What: any 4xx other than 401, 408, 429 and `notice_required` sets `rejected = true`. The flag is cleared only when the consumer count reaches zero (`refresh()`, line 280). `refresh()` returns early while it is set (line 285), so a change of the topic set does not retry, and nothing else does either. The shell always holds `crawler` and `rebuild`, so the count never reaches zero outside the sign-in screens.
- Failure scenario: a tab from a newer build asks for a topic an older server no longer has (a rollback; `crates/api/src/events.rs:977` answers 400 `unknown_topic`), or a reverse proxy answers 403/404 once while the server restarts. The stream goes to `stopped` and stays there: the status pill, live result counts, settings sync and visibility invalidation (`detail/visibility-events.ts`) stop silently until the page is reloaded, even after the consumer with the bad topic has unsubscribed.
- Suggested fix: clear `rejected` when the topic set differs from `connectedTopics`, and retry a rejected stream with a long backoff (or on `visibilitychange` / `onSessionOk`) instead of never.

#### WEBCORE-04 `LineChart` rebuilds uPlot on every data update once its shape or format has changed
- Severity: important
- Kind: resource
- Confidence: likely (reasoned from Svelte 5 dependency tracking; not run)
- Where: `web/src/lib/charts/LineChart.svelte:97-108,114-136`
- What: the rebuild effect is `void [shape, fmt]; create?.();`. On the first run `create` is undefined, so the effect depends only on `shape` and `fmt`, and the first chart is built from the import's promise callback (untracked). When `shape` or `fmt` later changes (bucket, unit, locale, time zone), the effect calls `create()` inside itself; `mount` reads `times`, `series`, `height` and the other props synchronously, so they become dependencies of the rebuild effect. From then on every new sample destroys and reconstructs the chart, as well as calling `setData`. The comment above the effect says the opposite ("New samples go through setData and redraw in place").
- Failure scenario: on Insights, change the bucket or range once, then let the series refresh: each refresh tears the chart down (hover legend and cursor reset, extra work per poll). The unit test passes because it checks the constructor count only before the first shape change (`LineChart.test.ts:66-76`).
- Suggested fix: `untrack(() => create?.())` in the effect; extend the test with a data update after the `unit` change.

#### WEBFEAT-04 Live log: a `resync` frame empties the view, also while paused, and reopens with no backoff
- Severity: important
- Kind: resource
- Confidence: confirmed for the wipe; suspected for the loop (not reproduced; it needs a sustained rate above about 256 matching lines between the history answer and the stream attach)
- Where: `web/src/lib/features/logs/logs.svelte.ts:285-307` (`handle`), `:135-174` (`open`); `crates/api/src/logs/stream.rs:258-270`
- What: on any `resync` the client calls `open()`. That empties `lines` and `heldBuf`, zeroes the counters, refetches the newest 500 lines and reconnects, with `paused` left true. The server keeps the stream going after `lagged`, and treats a resume more than 256 matching lines behind as `lagged` again (`docs/decisions/2026-10-23-B-log2.md:18`). `open()` is not routed through `backoff()`.
- Failure scenario: (1) the user pauses to read a burst; one `lagged` resync replaces the frozen view (up to 10,000 lines) with the newest 500, although the header comment says pause freezes what is shown. (2) At a sustained high rate (Everything verbosity on a busy crawler) each reopen can be answered by another `lagged`, so the tab issues a `GET /logs` plus a stream request per iteration as fast as the network allows, at the moment the server is busiest.
- Suggested fix: on `lagged`, keep the lines and the open stream and show the skipped count (the server's design). Reopen only for `restarted`, `expired` and `malformed`, and send repeated reopens through `backoff()`. Add a `resync` test.
- Tracked?: `docs/decisions/2026-10-31-S-logs-1.md:5` records "A `resync` reloads from the ring", so the reload is deliberate. The paused case and the missing backoff are not recorded.
