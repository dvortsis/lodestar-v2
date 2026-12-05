# X-crfix-integrations: INTEG-01 to INTEG-04 and LOGSET-03 fixes (important, integrations and notifications)

Runner brief, 2026-12-05. Opus, core work: notifications delivery, the RSS feed and sends. From the 2026-11-13 full code review, re-checked against main on 2026-12-04 (runner records r32); line numbers below are the review's and have moved. These findings are not held, apart from INTEG-04 (see below); the text is the review's own.

- **Branch:** `slice/X-crfix-integrations` from current main. **PR title:** `X-crfix-integrations: Code review: INTEG-01 to INTEG-04 and LOGSET-03 fixes (important, integrations and notifications)`. If step 0 splits it, the parts are `X-crfix-integrations` (part 1) and `X-crfix-integrations-b` (part 2), and the titles say so.
- **Owns:** `crates/integrations/**`, `crates/api/src/insights.rs`, `crates/api/src/alerts.rs`, `crates/api/src/export.rs`, `crates/api/src/settings/**`, `crates/api/src/dto/settings.rs`, `crates/lodestar/src/settings/notifications.rs`, `web/src/lib/features/settings/**`, `web/src/lib/ui/lists/**`, `docs/decisions/*-X-crfix-integrations.md`. Anything else (the generated API files, `crates/api/src/torrents.rs`, `crates/lodestar/src/services.rs`, the logs catalogue, metrics, `docs/user/**`, size limits) is granted at step 0.
- **One at a time with X-sec-S7-01-04 (#1320),** which shares the integrations crate and `crates/api/src/**`. Step 0 can start now; branch from main only after the runner says #1320 has merged. X-crfix-api-insights (APIFEAT-03, -04, -06: the digest and events) follows this slice.
- **Spec:** `docs/architecture.md` §8 (saved searches and alerts), §9 (integrations), §10.9.7 (digest), §12 and §18.7 (private results stay local); `docs/build-plan.md` §0.2 (the "Wrong results and lost state" row: Settings must not show notifications as live while nothing is sent); `runner/standards.md`; `docs/metrics.md`.
- **Communication:** message the runner (`send_message`) for step 0 and `ready <PR> <full sha>`.

## Step 0
Send the runner:
- **Scope for INTEG-01 and LOGSET-03**, with both options sized:
  - (A) build delivery: a dispatcher from alert matches (and update and health events) to the routed channels through `notify::deliver`, with a bounded queue, a dedup key that survives a restart, private results mapped as §18.7 requires, `record_delivery`, and the Updates "Notify me" switches read; or
  - (B) Settings says plainly that nothing is sent yet ("not active yet", as Transport's fields do), and the privacy summary says "saved" only when something is.
  Recommend one. If (A), say whether webhooks get a signature before the contract ships (the review's design note), and what the digest part leaves for X-crfix-api-insights.
- **INTEG-02:** one shared magnet builder for the five sites (or the ones in your owns, with the rest granted), and the v2-only case in tests.
- **INTEG-03:** wire `files` into `ClientSend` (single hash, capability-checked) plus the UI action, or record the deferral and remove the claim. Recommend one.
- **INTEG-04:** the runner gives its text by message. Check whether #1320 already closed it; if so, say so and drop it.
- The files you expect to change, an estimate of changed lines (split if over ~1,500), and the tests (each must fail without its change).
Wait for the runner's go.

## Rules
- No CPU load tests 06:00Z–15:00Z. No fixed sleeps; condition waits use deadlines of at least 10 s.
- Untrusted network input and credentials: run /security-review on the diff.
- Follow `.claude/skills/steward/SKILL.md`. The runner merges.

## Findings (from the review)

### INTEG-01 No notification is ever delivered: alerts, updates, health and the digest have senders, settings and a working "Send test", but no dispatcher
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/api/src/alerts.rs:61-73`; `crates/integrations/src/notify/mod.rs:302-342`; `crates/integrations/src/metrics.rs:35-53`; `crates/api/src/settings/checks.rs:349-352`; `crates/lodestar/src/settings/notifications.rs:1-12`, `:88-95`; `web/src/lib/features/settings/screens2/channels.ts:7-14`; `docs/architecture.md:267`
- What:
  - `notify::deliver` (the retry loop), `RetryPolicy` and `IntegrationMetrics` have no caller outside the integrations crate. The only production call of `Notifier::attempt` is the Settings test message in `checks.rs`.
  - `route_alerts`, `route_updates`, `route_health` and `digest_channels` are saved, validated and shown, and nothing reads them (a grep of `crates/` outside `crates/lodestar/src/settings/` finds no reader).
  - `alerts.rs` says so itself: "Nothing sends on them yet; sending waits for the notifications settings section". That section has since merged.
  - `IntegrationMetrics::record_send` is not called by `POST /send` either; Insights reports `sends: None` honestly (`crates/api/src/insights/stages.rs:754`).
- Failure scenario: a user sets up ntfy, presses "Send test" (it arrives), ticks ntfy under "Alerts go to" and saves. A saved search then matches new torrents. The app badge and the RSS feed update; no ntfy message is ever sent, and nothing in the UI or the log says that routing does nothing.
- Suggested fix: add the dispatcher slice (percolator result → `Notification` with `PRIVATE_SOURCE` mapped to `private_source` → `deliver` per routed channel → `record_delivery`), with a bounded queue and a dedup key that survives a restart. Until it lands, hide or label the routing fields.
- Tracked?: acknowledged in three decisions files, with no slice carrying it. `docs/decisions/2026-10-23-B11c.md` ("Left to the sender follow-up"), `docs/decisions/2026-11-07-SRC-G.md:62` ("nothing builds alert notifications from the store yet"), `docs/decisions/2026-10-23-S-alerts.md:8`. `runner/slices.yaml` and `docs/build-plan.md` (which lists the notifiers as "already built") have no dispatcher slice that I could find. Rated important, not blocking, because the deferral is recorded; it is a spec gap against §8 if it reaches 1.0.

### INTEG-02 The RSS feed's magnet enclosure is wrong for v2-only torrents
- Severity: important
- Kind: correctness
- Confidence: confirmed (by reading; not run)
- Where: `crates/api/src/alerts.rs:356-369`; `crates/integrations/src/notify/rss.rs:89-118`. Same shape outside this area: `crates/api/src/torrents.rs:631-635`, `crates/api/src/export.rs:870-876`.
- What: `feed_xml` passes `hex(&row.info_hash.0)` to `RssMagnet`, and `magnet_url` always writes `magnet:?xt=urn:btih:<hash>`. For a v2-only torrent the stored `info_hash` is the truncated v2 hash. `send.rs:252-263` documents that this is "the truncated v2 hash, which no client can use as a v1 hash" and builds `btmh:1220<v2>` instead; `torznab.rs:352-365` does the same. The feed, the detail view and export do not.
- Failure scenario: a saved search with RSS matches a v2-only torrent. A feed reader or download client takes the enclosure `magnet:?xt=urn:btih:<truncated sha-256>`; the client joins the swarm but rejects the metadata (its SHA-1 doesn't match), so the download never starts. "Send to client" for the same torrent works.
- Suggested fix: one shared magnet builder (the logic in `send.rs::topic` or `torznab.rs::magnet`) used by all five sites; give `RssMagnet` the exact topic instead of a bare 40-hex hash. Add a v2-only case to the feed test.
- Tracked?: not found.

### INTEG-03 "Send selected files" and `.torrent` sends are built in every adapter and reachable from nothing
- Severity: important
- Kind: gap
- Confidence: confirmed
- Where: `crates/api/src/settings/send.rs:347-352` (`selected_files: None`, magnets only); `crates/api/src/dto/settings.rs:450-457` (`ClientSend` has `client` and `hashes` only); `docs/architecture.md:481`, `:2561-2569`; `web/src/lib/ui/lists/Tree.svelte:4`
- What: the five torrent adapters implement and test file selection (`select_files`, `Selection::Pending`), `add_torrent_file` and `categories`. No API route takes a file selection or sends a cached `.torrent`. The only production calls into `DownloadClient` are `test` (`checks.rs:151-152`) and `add_magnets` without a selection (`send.rs:374-375`); a grep finds no production caller of `DownloadClient::categories`, `add_torrent_file` or `add_magnet` with a selection.
- Failure scenario: §10.5 promises per-file checkboxes for "Send selected files" in the detail file tree. The tree component mentions them; the send request can't carry them, so the feature can't work whatever the UI does.
- Suggested fix: either add `files` to `ClientSend` (single hash only, capability-checked) and the UI action, or record the deferral and remove the claim from the UI comment.
- Tracked?: not found in `runner/slices.yaml`, `docs/build-plan.md` or `docs/decisions/2026-11-01-S-send.md`. The Usenet half (SABnzbd, NZBGet `add_nzb`) is tracked as UN-3 and UN-4.

### LOGSET-03 Three settings groups are saved and shown as live, but nothing reads them
- Severity: important
- Kind: gap
- Confidence: confirmed (by grep for every consumer; only the registry, the test endpoint and the privacy banner touch them)
- Where: `crates/lodestar/src/settings/notifications.rs:86-95, 255-257` (`route_alerts`, `route_updates`, `route_health`), `settings/updates.rs:86-93` (`notify_before`, `notify_after`, `notify_failure`), `settings/insights.rs:55-67` (`digest`, `digest_day`, `digest_hour`, `digest_channels`, `query_logging`, `query_retention_days`), `settings/privacy.rs:30-33`, `crates/api/src/insights.rs:1879`
- What:
  - No code subscribes to `Notifications` outside `POST /settings/test`. Alerts, update news and health problems are never delivered to ntfy, Discord, email or the webhook, whatever the routes say. The module doc says "delivery reads them" (`notifications.rs:2-3`).
  - The Updates section's three "Notify me" switches are read by nothing; `notify_after` and `notify_failure` default to on.
  - The Insights section's digest schedule and channels are read by nothing. `query_logging` gates nothing (no search writes the query log), and the 30-day prune doesn't read `query_retention_days`.
  - The Overview's privacy summary still reports `query_logging: true` as "searches are being saved" when nothing is saved.
  - The UI presents all of these as working settings. Only the Transport fields carry a "not active yet" label (`web/src/lib/features/settings/messages/en.json:129-132`); Notifications reads "Where alerts, updates and health messages go."
- Failure scenario: an admin sets up ntfy, passes "Send test", routes Health to it and relies on it for a full disk or a stalled crawler. No message ever arrives.
- Suggested fix: either wire a deliverer (and the query log) or label these fields "not active yet" as Transport's are, and have the privacy summary say "saved" only when something is. Add a slice so it isn't lost.
- Tracked?: recorded as follow-ups in `docs/decisions/2026-10-31-B-settings-sections-b.md:23-25` ("notification routing has no deliverer"; "nothing writes the query log … the 30-day prune doesn't read `query_retention_days`"). I found no slice for either in `runner/slices.yaml`, and `docs/build-plan.md:122-126` (Track M7's remaining work) doesn't list them. The UI wording isn't covered by that record.


### INTEG-04 (important, integrations)
The text comes from the runner by message.
