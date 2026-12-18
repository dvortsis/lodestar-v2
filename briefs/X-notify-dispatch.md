# X-notify-dispatch: notifications are delivered
**Model:** Opus. **Branch:** `slice/X-notify-dispatch`. **PR title:** `X-notify-dispatch: <title>`.

## Why
Alerts, updates, health and the digest have senders, settings and a working "Send test", but nothing delivers them. `notify::deliver`, `RetryPolicy` and `IntegrationMetrics` have no production caller, and nothing outside `crates/lodestar/src/settings/` reads `route_alerts`, `route_updates`, `route_health` or `digest_channels`. The channels are labelled "(not active yet)" until this slice lands. Owner decision §2.107 (item 68): alerts ship in 1.0 only if this merges before R-v1-cut.

## Spec
- `runner/standards.md` (the bar; this slice also gets `/security-review`);
- architecture §8 (saved searches → alerts), §10.9.7 (the digest), §18.7 (private results stay local);
- `crates/integrations/README.md` (the rules every channel follows);
- `runner/slices.yaml` entry `X-notify-dispatch`;
- decisions: `2026-10-23-B11c.md`, `2026-11-07-SRC-G.md`, `2026-10-23-S-alerts.md`, and X-crfix-integrations' and X-crfix-api-insights' decisions files (the labels, the privacy summary, the digest scope moved here).

## Build
1. **The dispatcher:** alert matches (the percolator's results), update and health events become `Notification`s, delivered through `notify::deliver` to every channel routed for that source, with `record_delivery`/metrics.
   - The queue is bounded; overflow is counted, never blocks the writer or the percolator.
   - Shutdown drains or drops within a deadline.
2. **De-duplication:** a store table (one migration, the next free number at push time) keyed so a restart never re-sends and a crash never loses more than the in-flight item. Bounded retention.
3. **§18.7:** a result from a private source is mapped to `private_source` and never leaves the machine in a notification body, title, link or digest.
4. **Webhook signing:** HMAC-SHA256 over the exact body, with a timestamp; the secret is a `Secret`, generated per channel, shown once.
5. **The digest (APIFEAT-04, option B):** its scheduler and sending. Due time, one catch-up of the latest missed period, once per period across restarts through the de-duplication table.
6. **Labels:** the "(not active yet)" labels and Start here's hidden "Get alerts on your phone" come off for what this slice makes work; anything still inactive keeps its label (X-aud-inactive-cta).

## Owns
- `crates/integrations/**`;
- `crates/store/src/`: one new module for the delivery and de-duplication tables, its `mod` line in `lib.rs` and the migration entry in `schema.rs`. Nothing else in the store without asking: other open slices own `filter.rs`, `lib.rs` paths, `wanted.rs` and `snapshots.rs`;
- `crates/store/tests/<your new file>.rs`;
- `crates/lodestar/src/settings/notifications.rs`, `crates/lodestar/src/settings/insights.rs`, and the dispatcher's wiring in `crates/lodestar/src/services.rs` (a few lines; X-rejudge-parallel adds one line there later);
- `crates/api/src/alerts.rs`, `crates/api/src/digest.rs`;
- `web/src/lib/features/settings/**` (labels only), regenerated `web/src/lib/api/openapi.json` and `schema.d.ts` if the API changes;
- `docs/metrics.md` rows for new metrics; `docs/decisions/*-X-notify-dispatch.md`.

## Step 0 (no code before the runner's ruling)
- The plan: where events enter, the queue and its bound, the de-duplication key, restart and crash behaviour, the private-source mapping, signing format.
- Owns confirmed (say if you need more), the migration number you expect, and the size. Split before launch if over about 1,500 lines (for example the digest as part 2).

## Tests
- Delivery to each routed channel kind against local test servers; nothing to unrouted channels.
- No re-send across a restart; a crash between send and record re-sends at most once.
- A private-source match never appears in any outgoing body.
- A full queue counts and drops without blocking.
- Signature verifies with the shared secret and fails with a changed body.
- The digest: due, missed-once catch-up, once per period across restarts.
- No fixed sleeps; deadlines of at least 10 s.

## Process
`.claude/skills/steward/SKILL.md`. `ready-local` before the first push (delta stat, test names), then `ready <PR> <full sha>`. The runner merges.
