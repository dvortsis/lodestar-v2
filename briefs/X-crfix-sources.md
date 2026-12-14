# X-crfix-sources: SRC-04, SRC-05, SRC-06 and WEBFEAT-03 fixes (important, sources)

Runner brief, 2026-12-14. Opus, core work: plugin state, the HTTP limiter and the torrent cache, which handle untrusted network input. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32) and again by M8-SEC-3 on 2026-12-14 (all four still open; SRC-05 is part-fixed, see below). Line numbers are the review's and have moved. These findings are not held; the text is the review's own.

- **Who decided:** the runner, building again on the owner's word (2026-12-13, "Continue as the orchestrator with up to 4 slots"). R-v1-cut waits on this slice.
- **Branch:** `slice/X-crfix-sources` from current main.
- **PR title (exact):** `X-crfix-sources: Code review: SRC-04, SRC-05, SRC-06 and WEBFEAT-03 fixes (important, sources)`.
  - If step 0 splits it (over ~1,500 changed lines), the parts are `X-crfix-sources` (SRC-04, SRC-05) and `X-crfix-sources-b` (SRC-06, WEBFEAT-03), and the titles say so.
- **Owns:**
  - `crates/sources/src/**` and `crates/sources-plugins/src/**`;
  - `crates/lodestar/src/torrent_cache.rs` and `crates/pipeline/src/lib.rs`;
  - `crates/api/src/dto/ops.rs`;
  - `web/src/lib/features/sources/**`, `web/src/lib/api/openapi.json` and `web/src/lib/api/schema.d.ts`;
  - `docs/decisions/*-X-crfix-sources.md`.
  - Anything else (tests outside these crates, `crates/api/src/ops.rs`, metrics, the logs catalogue) is granted at step 0.
- **Not beside:**
  - the store slices (X-sec-S1-25 is running in `crates/store/**`). Don't touch the store; use the existing `PluginState` (SRC-01, merged in #1338).
  - Keep out of `crates/sources/src/consent.rs` and `crates/pipeline/src/control.rs` (another slice's lane).
- **Earlier work to read first:** the decisions files for X-crfix-enrich (#1338), X-sec-cr-sources (r1 to r3), SRC-0, SRC-13 and SRC-15c.
- **Spec:** `docs/architecture.md` §18 (sources); `docs/metrics.md`; `runner/standards.md` §5.
- **Communication:** message the runner (`send_message` to session_01EYhgh4JX3AmHzKXPjYCoUg) for step 0, `ready <PR> <full sha>`, or a blocker.

## Step 0
Send the runner:
1. **Each finding:** whether it still holds on current main, with file:line.
2. **SRC-04:**
   - where the last poll is recorded (in `Client::poll` itself, so every plugin gets it);
   - how `try_poll` is seeded at start;
   - the start-up jitter;
   - what the Usenet daily cap keeps across a restart.
3. **SRC-05:**
   - what happens when every cache is held: wait with shutdown, or re-queue;
   - when an interest key counts as seen, and the expiry for `seen`;
   - the drop counter.
4. **SRC-06:** the `SourceHealth` fields (state, until, last status class, last poll, last parse summary), and how a plugin reports a failed poll.
5. **WEBFEAT-03:** the saved non-secret `config` on `Source`, and the form starting from it. Secrets are never returned.
6. **Scope:** the files, any owns to grant, an estimate of changed lines (split if over ~1,500), and the tests. Each test must fail without its change. Use a paused tokio clock for time.

Wait for the runner's go.

## Rules
- **Untrusted input:** sources and plugins handle untrusted network input, so run /security-review on the diff.
- **Timing:**
  - no fixed sleeps;
  - use a paused tokio clock, or condition waits with deadlines of at least 10 s.
- **Claims:** check every claim in the PR body and the decisions file against the code and tests before `ready` (B-7).
- **Process:**
  - Push once per round of fixes, and write branch names in full.
  - Follow `.claude/skills/steward/SKILL.md`.
  - The runner merges.

## M8-SEC-3's re-check (2026-12-14, main da783222)
- **SRC-04:** Nyaa, Academic and Prowlarr keep no state for their poll gate or daily cap; only archive.org's cursor and the full scrape persist.
- **SRC-05:**
  - `lookup` now passes over a held cache instead of failing.
  - With every cache held, each queued lookup still ends as `Miss::Failed` at once, with no wait. That's the part to fix.
- **SRC-06 and WEBFEAT-03:** unchanged.

## Findings (from the review)
### SRC-04 Feed plugins poll at once on every start; no plugin persists its last poll as SRC-0 said it would
- Severity: important
- Kind: gap
- Confidence: confirmed (latent)
- Where: `crates/sources/src/http.rs:869-890` (`try_poll`, in-memory), `crates/sources-plugins/src/nyaa.rs:202-256`, `academic.rs:140-189`, `archive_org.rs:200-255`, `prowlarr.rs:580-604,697-759`, `prowlarr.rs:141-196` (`UsenetPolls`, the per-indexer daily API-hit cap, also in memory); `docs/decisions/2026-11-01-SRC-0.md:48`
- What: the poll gate and the daily quotas live in the limiter, which "is in memory and resets on restart". SRC-0's decision covers that with "a feed plugin stores its last poll time where a restart-loop would otherwise poll early". Only the full scrape does. Nyaa (§18.1: at least 5 minutes), Academic (hourly), Internet Archive (hourly) and each Prowlarr indexer (15 minutes) are polled the moment the plugin starts, whatever the time since the last poll. (The torrent cache's feeder waits one 60 s interval after start, so it is the mildest case.)
- Failure scenario: a container in a crash loop with `restart: always` (or a user restarting to apply settings, which Prowlarr and the torrent cache require) polls Nyaa on every start, far inside its 5-minute cap, and every indexer behind Prowlarr at once; with the Usenet setting on, the 48-hits-a-day cap per indexer restarts too. Third parties ban for this.
- Suggested fix: record each unit's last poll as wall-clock time in `PluginState` (after SRC-01) inside `Client::poll` itself, so every plugin gets it, and seed `try_poll` from it at start; add start-up jitter so plugins do not all fire in the same second.
- Tracked?: the rule is in `docs/decisions/2026-11-01-SRC-0.md:48`; no slice implements it for these plugins.

### SRC-05 The torrent cache throws away queued lookups whenever every cache is backing off, and a dropped interest lookup is never retried
- Severity: important
- Kind: correctness
- Confidence: confirmed by reading (latent: External class)
- Where: `crates/sources-plugins/src/torrent_cache.rs:800-822` (`lookup`), `:1032-1060` (run loop: `Err(_) => {}`), `crates/lodestar/src/torrent_cache.rs:200-226` (`seen`), `:227-250` (page feed), `:52,61`
- What: `lookup` passes over a cache whose host or unit is not `Ready` and returns `Miss::Failed` without waiting. With one listed cache (the common case), any failure puts it in back-off for at least 60 s and up to 6 h, and a 401/403 blocks it for 6 h. During that time the run loop takes each queued lookup, fails it instantly and moves on, so both lanes drain at once. The host feeder then (a) refills 64 unverified keys every `PAGE_EVERY` (60 s), each discarded the same way, so the cursor walks the table without asking anything, and (b) has already put each interest key in `seen` because the push succeeded, so opening the same torrent again does nothing until 4,096 other keys have been seen or Lodestar restarts.
- Failure scenario: the cache returns one 502. The user opens a torrent's detail a few seconds later; its lookup is dropped, and every later open is skipped by `seen`. Over a 6 h back-off about 23,000 unverified keys are passed over until the next round.
- Suggested fix: when no cache is ready, wait (with the shutdown select) until the earliest one is, or put the lookup back; mark an interest key seen only when a cache was actually asked, and give `seen` an expiry. Count the drops (`Stats::skipped` counts caches, not lookups).
- Tracked?: not found. `docs/decisions/2026-11-05-SRC-13.md` records "passed over, not waited out" for one cache among several, not the all-held case.

### SRC-06 A source whose every poll fails still reads as healthy; the limiter's "blocked by source" state and the parsers' summaries reach nobody
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/api/src/dto/ops.rs:233-246` (`SourceHealth`: `last_error`, `last_run`, `running`, two counts); `crates/sources/src/http.rs:648-654,919-945` (`HostState`, "as the Sources screen shows it", `state`/`unit_state` used only by the torrent cache and `identify::timed_out`); `crates/sources-plugins/src/nyaa.rs:231-237`, `academic.rs:169-175`, `archive_org.rs:252-257`, `prowlarr.rs:740-745` (non-200 answers and the parser's `Summary.stop`/`skipped` discarded); `crates/pipeline/src/lib.rs:947-955` (`last_error` set only when `run` returns `Err`)
- What: the plan's SRC-0 and SRC-14 promise a "blocked by source" state and per-source health. The API's health has no field for a host that is blocked or backing off, and plugins swallow every failed poll (`_ => return Poll::Done`) and every parser stop reason. Only a plugin that ends its run with `Err` (Prowlarr on a refused key or a setup error) sets `last_error`; such a plugin is then never restarted until the next start.
- Failure scenario: Nyaa answers 403 (blocked for 6 h, again and again), or its feed changes shape so every item is skipped as `no_hash`, or DNS fails. Settings → Sources shows the source enabled and running with no error; the only sign is a yield of 0.
- Suggested fix: expose per-plugin limiter state (worst host/unit state with its `until`, last HTTP status class, last poll time) and the last parse summary through `SourceHealth`; have plugins report a failed poll to a shared status instead of discarding it.
- Tracked?: not found (SRC-14a/14b decisions cover egress status and the unenforced schedule/agents only).

### WEBFEAT-03 Saving a source's settings replaces every saved setting with what the form shows, and the form always starts from defaults
- Severity: important
- Kind: data-loss
- Confidence: confirmed (a recorded decision; listed because the follow-up has no slice)
- Where: `web/src/lib/features/sources/config-form.ts:149-157,236-262`; `web/src/lib/features/sources/ConfigDialog.svelte:52-64`; `web/src/lib/features/sources/SourcesScreen.svelte:139`
- What: `Source` carries no saved `config`. The dialog fills each field from the schema default, and `PATCH /sources/{id}` with `config` replaces the whole config. The dialog's intro says so, and Save is disabled when a setting can't be drawn.
- Failure scenario: a user who saved a list of feed or cache addresses opens Settings… to change one number. The list field shows its default (empty). Saving discards the saved list unless every value is typed again. The intro sentence is the only guard.
- Suggested fix: return the saved (non-secret) `config` on `Source` and start the form from it, as the decision file proposes. Until then, ask for a second confirmation that names what is replaced.
- Tracked?: recorded in `docs/decisions/2026-11-07-SRC-15c.md:16` ("Follow-up for the API: return the saved `config`"). No slice for the follow-up found in `runner/slices.yaml`.

