# X-ui-copy-joins

Runner brief, 2026-12-20T02:40Z. Web only. Small UI-copy polish, from the #1592 and #1594 reviews.

## Owns
- `web/src/lib/features/insights/overview/Exceptions.svelte` (the `ephemeral_ports` message only)
- `web/src/lib/features/settings/screens2/ChannelsWidget.svelte`
- the keys these use in `web/src/lib/features/insights/messages/{en,zh}.json` and `web/src/lib/features/settings/messages/{en,zh}.json`, and in any other locale file that carries them
- the features' unit tests and e2e specs, `web/.size-limit.mjs` if needed, and `docs/decisions/2026-12-20-X-ui-copy-joins.md` with a heading naming the PR
- docs/user images, only if a change alters a screen the guide shows (`npm run docs:shots`)

## What to build
1. **The ports exception's sentence join.** `Exceptions.svelte` ~l.86-88 joins `_ports_left` and `_ports_fix`/`_ports_lower` with an ASCII space, which leaves a stray space in zh. Give each joined sentence one message per locale (`{left} …` in en; zh with no space), as #1594 did for the core-gate exception. The English text stays word for word, and a zh test asserts no space.
2. **The repeated webhook-secret line on Settings → Notifications.** Each route shows the notice `settings_screen_webhook_needs_secret` ("Webhooks need a signing secret first.") and then help text ending "Webhooks need a signing secret." (`_route_alerts_help`, `_route_updates_help`, and any other route help that ends the same way). Say it once:
   - drop the sentence from the route help texts;
   - keep the notice, which shows only when it applies;
   - check the screen with and without a webhook secret.
   
   If the guide quotes those help texts (`docs/user/05-use-lodestar.md` 5.4, appendix B), update the quotes.
3. **Gates:** `npm run check`, vitest, the build and `size:ci`. A size limit that goes over follows §2.26: measured + 64 B, rounded up to 64 B, with each raise listed in the PR. Run the affected Playwright specs too.

## Process
Step 0: reply with your plan in a few lines; I'll approve it. Branch `slice/X-ui-copy-joins` from main, PR titled `X-ui-copy-joins: <title>`. Follow the steward skill and send `ready <n> <sha>` after ci-ok.
