# X-aud-inactive-cta

Slot 3. Web. Branch `slice/X-aud-inactive-cta` from current main. PR title `X-aud-inactive-cta: The UI stops inviting users to turn on features that do nothing yet`.

## Goal
From the 2026-12-12 audit (F-008, F-024, F-009; `runner/slices.yaml`). The UI doesn't invite a user to turn on something that does nothing yet. Re-check each item against current main at step 0:
1. **Start here's "Get alerts on your phone" and the alert channels.** Alerts ship in 1.0 (owner-decisions §2.107; the dispatcher merged in #1580). If they work end to end, they stay; confirm it and say so.
2. **Insights Serve:** it says query logging can be turned on, while `top_queries` is always empty. Relabel it until a writer exists.
3. **The Settings uTP row** reads "(not active yet)" while the switch is `dht.utp`. Bind the row to the switch, or remove it. A backend label change needs a runner grant.
4. **The Appearance help's low-resource claim:** correct it.
5. **Anything else** in Settings, Insights, Appearance or Help that invites a user to turn on something with no effect: list it at step 0.

## Rules
- A vitest pins the wording while the feature is off.
- en and zh.
- Size budgets: a raise needs the runner (§2.26).
- If a screen the guide shows changes, run `npm run docs:shots`.
- Step 0 first: findings per item, plan and owns. Wait for the go.

## Owns
- `web/src/lib/features/settings/**`, `insights/**`, `appearance/**`, `help/**`;
- `docs/decisions/2026-12-20-X-aud-inactive-cta.md`.

Run one at a time with X-aud-backup-truthful (settings).
