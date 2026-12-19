# X-notify-dispatch decisions

Notifications are now delivered. Before this, Settings → Notifications stored channels and routes, but only **Send test** sent anything. This is part 1. Part 2 (`X-notify-dispatch-b`) adds webhook signing, the digest and health. Owner decision §2.107 makes alerts a 1.0 feature only if this merges before R-v1-cut. The runner's step-0 ruling (2026-12-18) set the split, the file grants and the content-safety conditions recorded below.

## What is sent
- **Alerts and update news go to ntfy, Discord and email.** A dispatcher task (`crates/lodestar/src/notify_dispatch.rs`) sends them on `route_alerts` and `route_updates`.
  - **Alerts:** the `alerts` table is the source; the percolator (B9) already writes it. The dispatcher keeps a cursor, `notify.alerts_through`. Only saved searches with Alert on and not paused send, checked when the alerts are claimed and again when the message is built. Each search sends one message per wake, listing its new results. A batch's claims and the cursor move in one transaction.
  - **Update news:** update events go through a bounded tee (`notify_dispatch::offer_update`), on Unix from the update engine and on Windows from its update notifier. Update Advanced's **Notify me** switches choose which: new version found, installed, failed or rolled back.
  - **"Before" sends whenever a check finds a release** (`UpdateWhat::Available`), whatever the install mode, though §12.2's label says "before an automatic install". That mapping is the runner's decision for part 1.
  - **Each version is announced once per kind.** A `settings` key per kind (`notify.update.<kind>`) keeps the last version claimed, so a delivery row pruned later can't let "X is available" go out again. It's recorded only when some channel is routed, so a route added later still hears of the version. A failed send of update news isn't announced again when a later check finds the same version.
- **Webhooks aren't routed yet** (runner, 2026-12-18). An unsigned webhook would let anyone who can reach the receiver forge alerts. Signing, and a secret to sign with, come in part 2. Until then the webhook channel only takes **Send test**, and Settings says webhooks don't receive alerts or updates yet.
- **Health keeps "(not active yet)".** Part 2 sends transitions of `writer_stalled` and `index_lag`. Disk and backup keep their labels after that.
- **Each saved search's own `channels` bits are ignored** (runner, 2026-12-18). Routing is global, through `route_alerts`. No screen offers a per-search channel choice, and none may until those bits are wired.
- **The first start begins at the newest alert.** An existing install doesn't send its whole alert history the first time it runs this version.
- **The alerts page shows the U20 link** ("Get these on your phone: set up notifications"). It goes to Settings → Notifications, where part 1's channels now send.

## Content safety
- **Items are built from the store at send time, with the same check search uses.** Each item goes through `api::user_items::shown_row`: served (`serves`, not `LIST_PENDING`), not hidden by a rule, and not Adult while Adult is hidden. A result that fails the check is left out.
  - **Results held by B1's core gate** (`filter.core.gate`) aren't served, so they're left out too. They aren't sent later when they're released. A notification is about one moment, and sending it late would be confusing.
  - **If nothing is left,** the delivery is marked empty, nothing is sent, and `notify_empty_total` counts it.
- **A result from a private source never leaves the computer (§18.7).** Its name and hash appear in no channel's body. An alert whose results are all private says only how many new results there are, and that they're kept on this computer.
- **The delivery log stores ids, never names or hashes.** A row holds the saved search id and the torrent ids. A re-send after a crash rebuilds its items from the store with the served check, so anything hidden since is left out. Snapshots therefore have nothing new to purge (`snapshots.rs` notes V24).
- **Tests:**
  - every outgoing body (ntfy, Discord, email and webhook) with private results;
  - an all-private alert;
  - a result hidden or put back to pending between the claim and the send;
  - a re-send that rebuilds from the store;
  - a search paused after its alert was claimed;
  - a result held by the core gate;
  - an Adult result while Adult is hidden.
- **`verified` isn't checked again.** `shown_row` skips search's default `verified` filter, because the percolator matched the alerts under it already.

## Delivery
- **Each delivery is claimed before it's sent** (V24 `notify_deliveries`, keyed by dedupe key and channel). The keys are `alert:<search>:<newest alert id>` and `update:<what>:<version>`. A delivery is never claimed twice.
- **At most one re-send after a crash.** A send's start is counted on its row. At the next start, a row left pending after its send began is sent once more (up to 1,024 per start; more wait for a later one). A running dispatcher sends only rows never begun, so a send whose record couldn't be written waits for the next start too, and isn't repeated in the same run. A row that already started twice, or is over a day old, is given up and counted in `notify_stale_total`. The id is the same every time, so a receiver that reads it can drop the copy: email's `Message-ID`, and the webhook's `X-Lodestar-Delivery` once webhooks are routed. ntfy and Discord carry no id and may show the copy.
- **A failed send isn't retried later.** `deliver` makes up to 4 attempts, with waits from 2 s up to 60 s. After that the row is marked failed.
- **A store that can't be read leaves the row pending** for a later pass. It isn't marked empty, so a busy store doesn't lose a notification. After 3 failed builds in a row the row is given up (counted stale), so it can't hold up its channel for ever.
- **Routes are checked again at send time.** A row whose channel was taken off `route_alerts` or `route_updates` after it was claimed is marked empty, not sent.
- **Retention:** rows are pruned hourly, after 30 days or past the newest 10,000 finished rows. The count never takes a row not yet sent.
- **Off the writer and percolator paths.** The percolator only wakes the dispatcher (`Notify`), and the update engine only `try_send`s into a 64-event inbox. A full inbox drops the event and counts it in `notify_dropped_total`. A stalled channel blocks neither, and a test covers it.
- **Channels run apart.** Each channel has a long-lived worker with its own wake, which sends that channel's rows (the start's re-sends first). The claiming loop never sends: it claims new alerts, at most 8 batches per wake so a stop is never kept waiting, and then wakes every worker. Update events are claimed on their own task.
  - A channel that's down delays only its own messages, including alerts that come after it stalled. The claims and the inbox keep going.
  - If the update tee goes away, alerts still go out.
  - Tests cover each.
- **Shutdown:** the dispatcher is told to stop first, so its wait runs alongside the others.
  - A send under way gets 3 s, and a full stop waits at most 4 s for the dispatcher (`NOTIFY_STOP_WAIT`). A short stop (Windows closing the console) doesn't wait at all, so the saves come first.
  - A send cut off stays pending and goes once more at the next start.
  - A stop starts no new send: the row waits, never begun, for the next start.
  - Tests cover both.
- **Fixture mode sends nothing,** and shows no `notify_*` series.

## Metrics
- These families are new (`docs/metrics.md`, "Notification delivery"):
  - `notify_delivered_total{channel}` and `notify_failed_total{channel}`;
  - `notify_retries_total`, `notify_dropped_total`, `notify_empty_total`, `notify_stale_total` and `notify_unset_total`.
- **The Serve KPIs stay null** (`notifications_delivered`, `notification_failures`). The dispatcher feeds `IntegrationMetrics`, but nothing reads that into the Insights rollups yet. That needs a follow-up.

## Size budget
- **`Alert route (own JS + CSS)` goes from 35,932 B to 36,050 B** (runner, §2.26, 2026-12-18). That is +118 B, measured with `npm run size:ci`. While the U20 link was hidden, its markup and message were left out of the build. Showing it costs the 118 B, and it can't be trimmed further. The two settings bundles fit after their copy was shortened, with no raise.

## Files outside the brief (runner grants, 2026-12-18)
- `crates/lodestar/src/notify_dispatch.rs` (new) and its `mod` line. The wiring and the bounded stop are in `services.rs`, which the brief owns.
- `crates/lodestar/src/percolator.rs` (the wake), `crates/lodestar/src/update/engine.rs` and `crates/lodestar/src/update/windows/check.rs` (one call each, the tee) and `crates/store/src/snapshots.rs` (`KNOWN_THROUGH` and the V24 note).
- `crates/lodestar/src/metrics.rs` and `crates/store/tests/swarm.rs` (the v4-downgrade drop).
- `web/src/lib/features/alerts/notifications-link.ts` and its unit test; in `web/e2e/alerts.routes.test.ts`, the one assertion on the link; and the `Alert route` entry in `web/.size-limit.mjs`.
