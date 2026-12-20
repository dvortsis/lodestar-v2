# X-secret-set-refresh decisions (#1600)

In Settings → Notifications, a generated signing secret shows as set on the whole screen at once: the routes' "Webhooks need a signing secret first." notices go and their Webhook boxes turn on, with no reload. Calls were made by message with the runner and are flagged to the owner under §2.19.

Owns, by the runner's grants:
- `web/src/lib/features/settings/screens2/WebhookSecretWidget.svelte`, `refetch` in the `SettingsForm` interface and its bound methods (`form/form.svelte.ts`), and their tests (`screens2/Connections.test.ts`);
- the "Settings connection screens (on demand)" limit in `web/.size-limit.mjs`;
- the #1598 polish: `docs/decisions/2026-12-20-X-ui-copy-joins.md` and the en "lower" join in `web/src/lib/features/insights/overview/components.test.ts`;
- this file.

## The re-read after Generate (runner, 2026-12-20)
- **Where the state is:** a secret reads as set (`secretSet`) from the section's saved values: the field's source isn't `default`. The routes (`ChannelsWidget`) read it there.
- **After a successful Generate or Regenerate, the widget re-reads the notifications section** (`form.refetch('notifications', true)`). The re-read merges as the settings event's does, so unsaved edits on the screen stay, and it's silent: the change is the user's own, so nothing announces "Updated elsewhere." (runner, review of #1600). The server announces the section's new revision too; once the section is read at that revision, the event's re-read is skipped.
- **A failed Generate re-reads nothing:** the screen stays as it was, with the widget's note.
- **A failed re-read throws nothing to the page** (the form catches it): the widget's own "Set" and the new secret stay shown, and the next settings event or resync reads the section again.
- **There's no Clear to cover:** a secret is cleared only by saving a new webhook address, which re-reads the section as every save does.

## Size (runner §2.26, 2026-12-20)
"Settings connection screens (on demand)": 18,438 → 18,560 B, measured 18,453 B (+15 B), the measured size plus 64 B rounded up to the next 64 B.

## Tests
`screens2/Connections.test.ts`:
- Generate: the notices go and the Webhook boxes turn on, with no reload, and nothing says "Updated elsewhere.";
- a failed Generate leaves the notices and the boxes off, and reads nothing;
- an unsaved edit to another field on the screen (Mail server) survives the re-read;
- a failed re-read after Generate keeps the widget's "Set" and the shown secret.

Without the re-read, the first, third and fourth fail.
