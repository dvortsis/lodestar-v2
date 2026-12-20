# X-ui-copy-joins decisions (#1598)

Two UI-copy fixes from the #1592 and #1594 reviews: the Insights ports exception joins its two sentences as each language spaces them, and Settings → Notifications says that a webhook needs a signing secret once. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants:
- the `ephemeral_ports` message in `web/src/lib/features/insights/overview/Exceptions.svelte`, and its unit tests;
- the ports keys in `web/src/lib/features/insights/messages/en.json` and `zh.json`, and the route help keys in `web/src/lib/features/settings/messages/en.json` and `zh.json` (each feature's only two locales);
- the Notifications tests in `web/src/lib/features/settings/screens2/Connections.test.ts` (`ChannelsWidget.svelte` doesn't change);
- the quotes in `docs/user/appendix-b-settings-reference.md`, and `docs/user/images/settings-notifications.png`;
- this file.

## The ports exception's join (runner, 2026-12-20)
- **One message per locale joins the two sentences:** `insights_overview_exc_ports_left_fix` and `_left_lower` take the first sentence as `{left}`. en "{left} To fix it, …" and "{left} No port range …"; zh "{left}要修复…" and "{left}没有足够大的端口范围…", with no space after "。". The English wording is the same as the two-key text it joins. `_ports_fix` and `_ports_lower` are removed; nothing else used them.
- The same pattern as the core-gate exception's "No action needed." (#1594).

## The webhook-secret line, said once (runner, 2026-12-20)
- **The routes' help doesn't say it:** `settings_notifications_route_alerts_help` and `_route_updates_help` hold only what each route sends ("New results for your alerts.", "New versions, as Updates' “Notify me” chooses."), and no route help states the signing-secret rule.
- **The notice says it** ("Webhooks need a signing secret first."), and it shows in every state where a route can't send to a webhook: `ChannelsWidget` shows it under each route while the webhook has no signing secret, whether or not Webhook is ticked, and while the field is locked. No state leaves the rule to the help text alone.
- **The guide:** in appendix B, the alerts row quotes the help; the updates row paraphrases it, and neither repeats the rule. The Notifications screenshot in section 5.4 is taken again (`npm run docs:shots`, its one shot).

## Tests
- `components.test.ts`: the ports sentences joined with a space in en, and with none in zh, for the netsh fix and for lowering the intensity.
- `Connections.test.ts`: with no secret, every "need a signing secret" on the screen is the notice and the help doesn't repeat it; with a secret set, the Webhook boxes are on and nothing says one is needed.
- Playwright: `insights.routes` and `first-run.routes` (core, 52) and `settings-screens2b` (keyboard-only, 4).
