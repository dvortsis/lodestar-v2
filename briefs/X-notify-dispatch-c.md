# X-notify-dispatch-c: the digest
**Model:** Opus. **Branch:** `slice/X-notify-dispatch-c` from main after #1572. **PR title:** `X-notify-dispatch-c: <title>`.

## Why
Part 3 of X-notify-dispatch. Parts 1 (#1565) and 2 (#1572) deliver alerts, update news, webhooks and health notifications. Nothing sends the digest yet. Owner decision §2.107 covers alerts in 1.0; the digest completes the channels' sources.

## Spec
- The X-notify-dispatch brief (runner-state `briefs/X-notify-dispatch.md`, item 5) and the decisions files of parts 1 and 2 (`docs/decisions/2026-12-18-X-notify-dispatch.md`, part 2's file), which this extends.
- Architecture §10.9.7 (the digest, APIFEAT-04 option B) and §18.7 (private results stay local).
- `runner/standards.md`. This slice also gets a security pass.

## Design (pre-approved by the runner at part 2's step 0)
- **Schedule:** local `digest_hour` and `digest_day` (weekly) settings.
- **Dedupe key:** `digest:<period>:<due unix>` through `notify_deliveries`, so a period is sent once across restarts.
- **Catch-up:** only the latest missed period, once.
- **Content:** built at send time from aggregates. A private-source result is counted, never named, in any title, body or link (§18.7).
- **RSS digest:** stays inactive (a follow-up).

## Build
1. The scheduler: its due time, the catch-up, and sending through the routed channels (`digest_channels`).
2. "(not active yet)" comes off the digest's settings once it is sent.
3. Docs: the digest's integration notes in `crates/integrations/README.md`, if it applies.

## Owns
- `crates/lodestar/src/notify_dispatch.rs` (the digest's part);
- `crates/api/src/digest.rs`;
- `crates/lodestar/src/settings/notifications.rs`;
- `crates/store/src/notify_log.rs` (a migration only if needed; use the next free number at push time);
- `web/src/lib/features/settings/**` (the label);
- the regenerated openapi.json and schema.d.ts if the API changes;
- `docs/metrics.md` rows;
- `docs/decisions/*-X-notify-dispatch-c.md`.
- Ask before anything else.

## Step 0 (no code before the runner's ruling)
- The due-time computation across DST and clock changes.
- The aggregates the digest reads, and their store queries' cost at 50M.
- Owns confirmed, and size (about 650 lines expected).

## Tests
- Due at the set hour and day. One missed period is caught up once; older ones are not.
- Once per period across a restart.
- A private-source result is counted and its name, hash and link appear nowhere in what is sent (a no-names test over every channel's body).
- No fixed sleeps. Drive time with a clock parameter; deadlines of at least 10 s.

## Process
`.claude/skills/steward/SKILL.md`. Send `ready-local` before the first push, then `ready <PR> <full sha>`.
