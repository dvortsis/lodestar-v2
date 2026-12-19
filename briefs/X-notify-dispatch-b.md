# X-notify-dispatch-b: webhooks, the digest and health notifications
**Model:** Opus. **Branch:** `slice/X-notify-dispatch-b`. **PR title:** `X-notify-dispatch-b: <title>`.

## Why
Part 2 of X-notify-dispatch. Part 1 (#1565) delivers alerts and update news to ntfy, Discord and email. Webhooks are still unrouted and labelled "(not active yet)", and nothing sends the digest or health notifications. Owner decision §2.107: alerts ship in 1.0 only if dispatch merges before R-v1-cut. Part 1 did. This part rounds out the channels and sources.

## Spec
- The X-notify-dispatch brief (runner-state `briefs/X-notify-dispatch.md`, items 4–6), and #1565's decisions file `docs/decisions/2026-12-18-X-notify-dispatch.md`, which is the design this part extends.
- `runner/standards.md`. This slice also gets a security pass.
- Architecture §8, §10.9.7 (the digest) and §18.7 (private results stay local); `crates/integrations/README.md`.

## Build
1. **Webhooks routed:**
   - **Signing:** HMAC-SHA256 over the exact body, with a timestamp header. The receiver rejects a stale timestamp; give the window and a verify example in the integrations README.
   - **The secret:** a `Secret`, generated per channel and shown once in Settings, with regenerate. It never appears in logs, metrics, diagnostics or the API after creation.
   - Sends go through the guarded client, as the other channels do.
2. **The digest (APIFEAT-04, option B):**
   - its scheduler, due time, and one catch-up of the latest missed period;
   - once per period across restarts, through `notify_deliveries`;
   - private-source results are counted, never named (§18.7).
3. **Health notifications:** sent on transitions of `writer_stalled` and `index_lag`, once per transition, with a hysteresis so a flapping state doesn't spam.
4. **Labels:** "(not active yet)" comes off what this part makes work. Start here's "Get alerts on your phone" shows if part 1 left it hidden.

## Owns
- `crates/lodestar/src/notify_dispatch.rs`;
- `crates/integrations/**`;
- `crates/store/src/notify_log.rs` (a migration only if needed; use the next free number at push time);
- `crates/lodestar/src/settings/notifications.rs` and `insights.rs`;
- `crates/api/src/alerts.rs` and `digest.rs`;
- `web/src/lib/features/settings/**` and `web/src/lib/features/alerts/**` (labels and the secret UI);
- the regenerated openapi.json and schema.d.ts if the API changes;
- `docs/metrics.md` rows;
- `docs/decisions/*-X-notify-dispatch-b.md`.
- Ask before anything else, for example the health sources' crates.

## Step 0 (no code before the runner's ruling)
- The signing format: headers, timestamp window, and replay guidance.
- The secret's storage and display.
- The digest's schedule and its dedupe key.
- The health transition sources, and where they're observed.
- Owns confirmed, and size. Split if over about 1,500 lines, for example the digest as part 3.

## Tests
- A signature verifies with the shared secret and fails with a changed body or a stale timestamp.
- The secret is never in logs or the API after creation.
- The digest: due, one missed-period catch-up, once per period across restarts, private results counted only.
- Health: one notification per transition; flapping is damped.
- No fixed sleeps; deadlines of at least 10 s.

## Process
`.claude/skills/steward/SKILL.md`. `ready-local` before the first push, then `ready <PR> <full sha>`.
