# X-secret-set-refresh

Slot 3. Web only. Branch `slice/X-secret-set-refresh` from current main. PR title `X-secret-set-refresh: show the signing secret as set once it's generated`.

## Goal
In Settings → Notifications, generating a signing secret leaves the form's `secretSet` false. The "needs a signing secret" notices (ChannelsWidget) stay until the values reload. After a successful Generate (and after a Clear, if one exists), the screen shows the secret's state at once, with no reload.

## Scope
1. Find where Generate signing secret succeeds and where `secretSet` comes from. Update that state from the API response (or re-read the field) on success, and leave it as it is on failure.
2. Tests:
   - a component test: Generate → the notice goes, without a reload;
   - a failed Generate leaves the notice.
3. Carry these polish items from the #1598 review:
   - `docs/decisions/2026-12-20-X-ui-copy-joins.md`:
     - restate the history wording as current facts. For example: "The English wording is the same as the two-key text it joins."; "`_ports_fix` and `_ports_lower` are removed; nothing else used them."
     - the appendix line should read "the alerts row quotes the help; the updates row paraphrases it, and neither repeats the rule";
   - `web/src/lib/features/insights/overview/components.test.ts`: assert the en "lower" join (`portsException(null)` matches `/need about [\d,]+\. No port range/`).
4. Add a decisions file `docs/decisions/2026-12-20-X-secret-set-refresh.md`. Its heading gets (#n) in the fix round.

## Gates
`npm run check`, `npx vitest run`, `npm run build`, `npm run size:ci`. If a screenshot the guide shows changes, run `npm run docs:shots` and commit the changed images.

## Owns
- `web/src/lib/features/settings/` (the notifications screen and its widgets);
- the two decisions files;
- the insights components test.
