# X-crfix-api-insights: APIFEAT-03, APIFEAT-04 and APIFEAT-06 fixes (important, insights, digest and events)

Runner brief, 2026-12-05. Opus, core work: insights reads, the digest scheduler and the event-stream slot rules (concurrency). From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32). Line numbers below are the review's and have moved. These findings are not held; the text is the review's own.

- **Branch:** `slice/X-crfix-api-insights` from current main. **PR title:** `X-crfix-api-insights: Code review: APIFEAT-03, APIFEAT-04 and APIFEAT-06 fixes (important, insights, digest and events)`. If step 0 splits it, the parts are `X-crfix-api-insights` (part 1) and `X-crfix-api-insights-b` (part 2), and the titles say so.
- **Owns:** `crates/api/src/insights.rs`, `crates/api/src/insights/**`, `crates/api/src/digest.rs`, `crates/api/src/events.rs`, `crates/api/tests/**`, `crates/lodestar/src/services.rs`, `crates/lodestar/src/settings/insights.rs`, `crates/pipeline/src/rollups.rs`, `docs/decisions/*-X-crfix-api-insights.md`. Anything else (the generated API files, the Insights web screens, `web/src/lib/features/settings/notActive.test.ts`, metrics, logs catalogue, size limits, `docs/user/**`) is granted at step 0.
- **Sequencing:** X-sec-S7-05 (#1331) shares `crates/lodestar/src/**` and is about to merge. Step 0 can start now. Branch from main after the runner says #1331 has merged (or check `gh api repos/dvortsis/lodestar-v2/pulls/1331 --jq .merged`). X-crfix-platform follows this slice (it shares `services.rs`).
- **The ruling you build on (X-crfix-integrations, merged as #1329; its decisions file `docs/decisions/2026-12-05-X-crfix-integrations.md`):** Settings labels the digest, digest day, digest hour, digest channels, "Record searches" and "Keep searches for" "(not active yet)". Delivery of alerts, updates and health is `X-notify-dispatch` (not yet built). **The digest's schedule and sending stay with this slice,** reusing that dispatcher's per-channel send. Each slice takes off the labels for what it makes live, with `notActive.test.ts`'s keys.
- **Spec:** `docs/architecture.md` §10.9.7 (digest), §12, §18.7 (private results stay local); `docs/metrics.md`; `runner/standards.md` §5.
- **Communication:** message the runner (`send_message` to `@parent`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- For each finding, whether it still holds on current main, with file:line (X-crfix-web's slow retry of a rejected `/events` stream, WEBCORE-03, is client side; check what it changed).
- **APIFEAT-03:** the plan to read `SEARCHES` and `SEARCH_LATENCY` and fill Serve, the overview's `stages.serve`, the digest and the `insights` event. How p50/p95 come from the buckets, and what shows with too few searches.
- **APIFEAT-04:** two options, sized, and your recommendation:
  - (A) build the digest scheduler now (when it's due, catch-up after downtime without a burst, once per period across restarts, §18.7 private results) with its sending behind a narrow interface that X-notify-dispatch's per-channel send plugs into later, and only the in-app or RSS channels live until then; or
  - (B) leave the digest labelled "(not active yet)" and fold the scheduler into X-notify-dispatch's scope.
  Say which labels come off under each.
- **APIFEAT-06:** replace-oldest at the cap, a send deadline, TCP keepalive on accepted sockets. Say how each is tested without a fixed sleep (paused tokio clock or a deadline-based wait ≥10 s), and what a replaced stream's client sees.
- The files you expect to change, any owns you need granted, an estimate of changed lines (split if over ~1,500), and the tests (each must fail without its change).
Wait for the runner's go.

## Rules
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; condition waits use deadlines of at least 10 s.
- Event streams are network-facing resource limits: run /security-review on the diff.
- Check every claim in the PR body and the decisions file against the code and the tests before `ready` (B-7): each test you name exists, runs on CI, and fails without its change.
- Write branch names out in full when pushing (`git push -u origin slice/X-crfix-api-insights`).
- Push once per round of fixes. Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

### APIFEAT-03 Insights Serve is permanently null although its counters are recorded
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/api/src/insights/stages.rs:744-770` (`serve_kpi`, `serve`), `crates/api/src/insights.rs:1667-1671,1724-1729` (`Serve::default()`, `stages.serve: None`), `crates/lodestar/src/services.rs:1132-1147` (`searched` writes `metric::SEARCHES` and `metric::SEARCH_LATENCY`), `crates/pipeline/src/rollups.rs:35-37,155-156`
- What: Every search adds to the `SEARCHES` (by outcome) and `SEARCH_LATENCY` (by bucket) rollups, and the pipeline keeps and compacts them, but nothing in the API reads them. `GET /insights/serve` returns every KPI and every trend point as null, the overview's `serve` is `Serve::default()`, `stages.serve` is always `None`, and the digest and the `insights` SSE event carry the same nulls.
- Failure scenario: A user opens Insights → Serve after weeks of searching: searches, zero-result rate and latency p50/p95 all show a dash, and the stage strip's Serve tile is empty, although the data is in `rollup_hour`.
- Suggested fix: Read `SEARCHES` (dim = outcome) and `SEARCH_LATENCY` (key = bucket) with `read_metric` in `serve()`, fill `searches`, `zero_result_rate`, `latency_p50_ms`/`p95_ms` and the trend, and fill `stages.serve` in the overview and the digest.
- Tracked?: Deferred in `docs/decisions/2026-10-23-B11a.md` (lines 32 and 69, "when #48 merges"); the counters merged and no slice in `runner/slices.yaml` picks the read up.

### APIFEAT-04 The digest is rendered and previewed but never sent; its schedule settings do nothing
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/api/src/digest.rs:97-110` (`digest()`, whose only caller is `preview`), `crates/lodestar/src/settings/insights.rs:70-92` (`digest`, `digest_day`, `digest_hour`, `digest_channels`)
- What: Settings → Insights stores a digest frequency (off, daily, weekly), a day, an hour and channels. Nothing reads them: there is no scheduler and no `NotificationKind::Digest`. `GET /digest/preview` is the only consumer of the renderer.
- Failure scenario: A user sets the digest to weekly on Monday 03:00 with an email channel and saves. No digest ever arrives, and nothing says so.
- Suggested fix: Build the sender follow-up, or hide or mark the schedule fields "not available yet" until it exists.
- Tracked?: `docs/decisions/2026-10-23-B11c.md` lists it under "Left to the sender follow-up"; no slice for that follow-up is in `runner/slices.yaml`.

### APIFEAT-06 A session's event streams are refused for up to about 15 minutes after four connections die without closing
- Severity: important
- Kind: resource
- Confidence: likely
- Where: `crates/api/src/events.rs:583-603` (`acquire`: `SessionFull` past `max_per_session`, 4), `:413-428` (a slot is released only when the response body drops), `:1093-1104` (429 `too_many_streams`), `crates/lodestar/src/services.rs:838-850` (the listener: no TCP keepalive or write timeout; none found anywhere in `crates/lodestar/src`)
- What: A slot is freed when hyper drops the body, which needs the socket to fail. A client that vanishes without a FIN or RST (a phone leaving Wi-Fi, a VPN toggled, a NAT mapping dropped) leaves the connection open until the kernel gives up retransmitting the 15 s heartbeat, about 15 minutes with Linux defaults. Each reconnect takes a new slot, and the fifth is refused. Live queries already handle their cap by replacing the oldest; streams refuse the newest. A client that stays connected but stops reading keeps its slot with no limit, and its session is no longer re-checked, because the task is parked in `send` rather than at the heartbeat. I did not test this against a running server; it rests on the absence of any socket timeout in the serve path.
- Failure scenario: Two tabs on a laptop that changes network twice in ten minutes: four dead streams hold the session's four slots, both tabs get `429 too_many_streams` ("close a tab") on every 5 s retry, and no live counts, alerts or settings events arrive until the old sockets time out.
- Suggested fix: When a session is at its cap, close its oldest stream and admit the new one; give `send` a deadline (say two heartbeats) after which the stream ends; set TCP keepalive on accepted sockets.
- Tracked?: not found.

