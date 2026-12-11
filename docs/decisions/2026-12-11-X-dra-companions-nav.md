# X-dra-companions-nav decisions

Fixes DR-a-22 (`docs/review/v1/early/findings.md`; UI review I18): Companions stayed in the Settings navigation while `/companions` answered `503 companions_unavailable` and the screen only said companions are switched off.

## Hide the entry, not a "Not available here" row
- **Companions is left out of the navigation while companions are off in this process.** §10.10.2 says screens that can't act aren't shown in the navigation ("never shown as empty placeholders"). The Overview (§10.10.3) has no "Not available here" list: its sections are Needs attention, Start here and Changed from default, and none of them is for screens that can't act. Adding one would be a new Overview section, which neither §10.10.3 nor this slice owns.
- **Settings search and the command palette's "Settings: …" entries leave it out too**, with any fields such a screen has, so they never offer a screen the navigation hides. Both read one index (`find.ts`), which asks the same check.
- **A direct link still opens the screen**, which says "Companions are switched off in this copy of Lodestar." (unchanged), not a 404. The navigation then marks no item as current.

## How a screen says it can't act
- **A screen's lazy `iconLoad` module may export `available(): Promise<boolean>`** (`shell/screens.ts`). Companions' `icon.ts` answers false only for `503 companions_unavailable` from `GET /companions`. The navigation loads that module anyway (for the icon), so the registry entry stays as it was and no Settings first view carries the check.
- **`hiddenScreens()` (`shell/find-keys.ts`) asks every such screen once per page load**, after the navigation shows; the shell and Settings search share the answer. Until it answers the screen shows: with companions on, the entry never moves; with them off, it goes once the check answers (one request after the navigation shows). A check that fails any other way (signed out, offline, another error) keeps the screen: only the server's own "off" hides it.
- **Companions being switched on or off needs a restart**, so one answer per page load is enough.
- **The e2e harness answers `GET /companions` with an empty list by default** (`e2e/support/test.ts`), since every Settings page now asks and the operation has no documented example.

## Tests
- `shell/find-keys.test.ts`: the real registry; only Companions has a check; `503 companions_unavailable` hides it; `200`, `401`, another `503`, a `500` and no network keep it; asked once per page load.
- `shell/SettingsShell.test.ts`: the navigation drops a screen the check hides once it answers.
- `shell/find.test.ts`: the index offers neither a hidden screen nor its fields.
- `e2e/settings-companions-nav.routes.test.ts`: off, the navigation and Settings search leave Companions out and a direct link shows the explanation; on, both offer it.
