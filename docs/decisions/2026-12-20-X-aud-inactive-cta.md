# X-aud-inactive-cta decisions (#1604)

The UI doesn't invite users to turn on a feature that does nothing yet: Insights doesn't point to a search-log switch, the digest's RSS box is off and says it isn't active, and Appearance says what turns illustrations off. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants:
- `web/src/lib/features/settings/**`, `insights/**`, `appearance/**` and `help/**`;
- `docs/user/images/settings-insights-digest.png`;
- this file.

## Checked, no change (runner, 2026-12-20)
- **Alerts:** checked against the notify dispatcher (`crates/lodestar/src/notify_dispatch.rs`, started in `crates/lodestar/src/services.rs`). It delivers alerts, updates, health and the digest to email, ntfy, Discord and webhooks, so the alert screens' channel choices act.
- **uTP:** `transport.utp` and `transport.fallback_to_tcp` are in `INERT` (`settings/shell/screens.ts`), so no screen, find result or overview offers them. A test in `find.test.ts` pins that find returns no `#transport.` link for "uTP"; `screens.test.ts` pins the crawler screen.
- **Record searches (runner: leave as is):** the switch and its retention field are labelled "(not active yet)", their help says changing them only changes what's saved, and turning recording on keeps its privacy confirmation. Nothing else on the page points users to turn it on.
- About's diagnostics, the Network screen's read-only line and Help's alert RSS feed are accurate.

## Insights' Serve stage (runner, 2026-12-20)
- With no search log, the top-queries and zero-result tables say "Lodestar doesn't record searches yet, so there is nothing to list." (zh "Lodestar 目前还不记录搜索，因此没有可列出的内容。"). They point to no setting, since turning one on would record nothing.

## The digest's RSS box (runner, 2026-12-20)
- **Off unless chosen:** in "Digest goes to", the RSS box is labelled "RSS feed (not active yet)" (`settings_screen_channel_rss_inactive`, zh "RSS 订阅（尚未生效）") and is disabled, since the dispatcher has no RSS channel for the digest. A saved RSS choice keeps the box enabled, so it can be cleared and ticked again before saving; the zh label uses 尚未生效, as the file's other "(not active yet)" labels do.
- The field's help ("Not active yet: the RSS feed.") and the guide's quotes of it stay accurate. The Insights & digest screenshot in section 5 is taken again.

## Appearance's illustrations help (runner, 2026-12-20)
- The help says "Pictures in empty and first-run screens. The browser's data saver keeps them off too." (zh "空状态和首次运行页面中的图片。浏览器的流量节省模式也会让它们保持关闭。"). Illustrations go off only when the account turns them off or the browser's Save-Data is on; low-resource mode is a search setting and doesn't affect them.

## Tests
- `model.test.ts`: null query lists give each table the "doesn't record searches yet" text, with no "turn it on" or "Settings".
- `Connections.test.ts`: the RSS box is disabled and labelled not active while Email is enabled; a saved RSS choice is enabled and ticked, and can be unticked and ticked again before saving.
- `AppearanceScreen.test.ts`: the illustrations help names the data saver and not low-resource mode.
- `find.test.ts`: find offers no uTP switch.
- Playwright: `insights-stages.routes` (core, 33) and `settings-screens2b` (keyboard-only, 4); the `settings-insights-digest` docs shot.
