# X-overview-order-narrow decisions

The Overview's order below 1024 px (§10.10.2, UI review I12: "on a phone 'Needs attention' sits below 21 links"). X-settings-find left it for X-field-layout (`2026-11-22-X-settings-find.md`, "Below 1024 px the Overview still lists the screens first"), and X-field-layout (#1404) left it out because the Overview was outside its owns. This slice supersedes that pointer: the order is done here. Nothing a setting does changes, there are no server changes, and no size limit changed.

## The order (§10.10.2, §10.10.3)

- **Below 1024 px, `/settings` reads:** the search box, Needs attention, Start here, the list of screens (grouped, as before), then Changed from default. §10.10.2 names the first three before the list; Changed from default is the Overview's last part (§10.10.3), so it follows the list rather than pushing it further down.
- **At 1024 px and up nothing changes:** the search box and the list are the left pane, the Overview the right one, and the left pane is read first.
- **The DOM order is the order on screen at every width.** Nothing is moved with CSS `order` or grid placement, so reading and Tab order match what's seen (WCAG 1.3.2, 2.4.3).

## Runner's call, flagged to the owner (§2.19, §2.26)

- **Changed from default follows the list on phones,** so the list splits the Overview's own order (§10.10.3: Needs attention, Start here, Changed from default) below 1024 px. §10.10.2 puts the list right after Start here. Putting the list after Changed from default instead would push the screens further down on an install with many changes.
- **Below 1024 px the list arrives with the Overview.** While the Overview's chunk loads, `/settings` shows its heading and a loading line with no list. If that chunk fails, the page shows its error banner and Reload with no list; the app's own navigation and Back still work. Above 1024 px the list stays in the left pane in every case, as before. The alternatives each failed a check:
  - **Showing the aside's list until the Overview arrives, then hiding it,** moved the list down the page once on every first visit. It also failed three e2e specs (`settings.routes.test.ts` twice, `soak-followups.routes.test.ts`) that tap a link straight after loading: the link they found was hidden but still in the page, and the click waited for it until the test timed out.
  - **Rebuilding that copy when the Overview claims the list** cost 98 B more than hiding it on every Settings first view, over seven limits.
  - **A `:has()` rule that shows the list beside the error banner** cost 44 B more on every Settings first view, over four limits.

## How: one list, rendered where it's read

- **The shell owns the list.** `SettingsShell.svelte` keeps the navigation as one snippet. It renders the snippet in its aside, as before, and hands it to the page through context (`settings-nav`). The Overview renders the same snippet between Start here and Changed from default. With one source, the two places can't drift, and a search still replaces the list with its results in both.
- **One copy shows at a time, by width alone.** The aside's copy sits in a wrapper that is `hidden x-large:flex`, and the Overview's copy in one that is `x-large:hidden`. Both utilities are already in the global stylesheet. The hidden copy is `display: none` from the first render: it's out of the accessibility tree and the Tab order, so axe, a screen reader and the keyboard each meet one list, and no copy is ever hidden after it was shown.
- **A search hides the list in both places,** as before. The Overview's empty wrapper then takes no space (`:empty`, in its own stylesheet).
- **Crossing 1024 px with focus on a list link** (for example, rotating a tablet) hides the focused copy, and focus returns to the page. Following focus across would need a media-query listener in the shell, which every Settings first view would carry, so it isn't done.

## Size

Measured with `npm run size:ci` against main at the branch point (bytes, before → after). Every entry passes with its limit unchanged, and the global CSS is unchanged (14,395):

- every Settings first view except the Overview's is 23 B smaller (Filters 31,865 → 31,842, Upload 27,833 → 27,810, Companions 33,589 → 33,566, Sources 34,378 → 34,355);
- Settings OverviewScreen first view: 32,437 → 32,555 (+118, the Overview's chunk, 12,445 B under its limit);
- Settings overview (own JS + CSS): 10,333 → 10,315; Settings section (own JS + CSS): 33,631 → 33,615.

The shell pays for the snippet, the context and the wrapper by moving its own scoped rules to utilities the global stylesheet already has: `grid gap-8`, `x-large:items-start`, `w-full max-w-(--manuscript-width)`, `x-large:hidden` for the Back link, and `hidden`/`flex` with `x-large:flex` for the aside. Only the sticky position and the two-pane columns stay scoped.

## Tests

- **Unit:** `overview/OverviewScreen.test.ts` renders the Overview inside the shell and checks the DOM order (search, Needs attention, Start here, the list, Changed from default) and that the list is the shell's, every screen in navigation order; the Overview alone renders no list. It fails without the Overview's change.
- **e2e:** `e2e/settings-overview-narrow.keyboard.test.ts`, by keyboard alone with axe. At 390 px: one list on screen, DOM order and top-to-bottom order both search, Needs attention, Start here, the list, Changed from default; Tab from the search box reaches them in that order; no horizontal scroll; the list opens a screen and Back returns to the same order. At 1366 px: the list is the left pane and Tab reads it before the Overview. On main the 390 px test fails: the list comes right after the search box.

## Not done here

- **Status badges on the list** stay out, as X-settings-find decided: the shell has no status data on first view.
- **`e2e/settings-find.keyboard.test.ts`'s header** still says the phone order is deferred to X-field-layout. That spec is outside this slice's owns; the runner can drop the sentence in any later slice that touches it.
