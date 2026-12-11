# X-overview-order-narrow decisions

The Overview's order below 1024 px (§10.10.2, UI review I12: "on a phone 'Needs attention' sits below 21 links"). X-settings-find left it for X-field-layout (`2026-11-22-X-settings-find.md`, "Below 1024 px the Overview still lists the screens first"), and X-field-layout (#1404) left it out because the Overview was outside its owns. This slice supersedes that pointer: the order is done here. Nothing a setting does changes, there are no server changes, and no size limit changed.

## The order (§10.10.2, §10.10.3)

- **Below 1024 px, `/settings` reads:** the search box, Needs attention, Start here, the list of screens (grouped, as before), then Changed from default. §10.10.2 names the first three before the list; Changed from default is the Overview's last part (§10.10.3), so it follows the list rather than pushing it further down.
- **At 1024 px and up nothing changes:** the search box and the list are the left pane, the Overview the right one, and the left pane is read first.
- **The DOM order is the order on screen at every width.** Nothing is moved with CSS `order` or grid placement, so reading and Tab order match what's seen (WCAG 1.3.2, 2.4.3).

## Runner's call, flagged to the owner (§2.19, §2.26)

- **Changed from default follows the list on phones,** so the Overview's own order (§10.10.3: Needs attention, Start here, Changed from default) is split by the list below 1024 px. §10.10.2 puts the list right after Start here; the alternative, the list after Changed from default, would push the screens further down on an install with many changes.
- **The list moves once on the first narrow visit** (below), a layout shift while the Overview's chunk arrives, accepted so that the list is never missing if that chunk fails.

## How: one list, rendered where it's read

- **The shell owns the list.** `SettingsShell.svelte` keeps the navigation as one snippet: it renders it in its aside, as before, and hands it to the page through context (`settings-nav`). The Overview renders that same snippet between Start here and Changed from default. One source, so the two places can't drift; a search still replaces the list with its results in both.
- **One copy shows at a time.** The Overview's copy is hidden from 1024 px; below 1024 px the aside's copy is hidden while the Overview's is in the page (a `:has()` rule). Hidden is `display: none`, so the hidden copy is out of the accessibility tree and the Tab order, and axe, the screen reader and the keyboard each meet one list.
- **Both rules are in the Overview's own stylesheet,** which loads with its chunk, so the shell, and with it every Settings first view, carries none of it.
- **A search hides the list in both places,** as before; the Overview's empty wrapper then takes no space (`:empty`).
- **Crossing 1024 px with focus on a list link** (rotating a tablet) hides the focused copy, and focus returns to the page. The two-pane and one-column layouts are different pages of the same list, and following focus across would need a media-query listener in the shell, so it isn't done.
- **While the Overview loads, or if its chunk fails,** the aside's list stays where it was, after the search box, so the list is never missing on a phone. When the Overview arrives, the list moves below Start here. This is a one-time move on the first narrow visit, the same as Needs attention and Start here growing above the list as their reads come in, which the order requires anyway.

## Size

Measured with `npm run size:ci` against main at the branch point (bytes, before → after). Every entry passes with its limit unchanged, and the global CSS is unchanged (14,395):

- every Settings first view except the Overview's: −45 each (Filters 31,865 → 31,820, Upload 27,833 → 27,788, Companions 33,589 → 33,544, Sources 34,378 → 34,333);
- Settings OverviewScreen first view: 32,437 → 32,590 (+153, the Overview's chunk, 12,410 B under its limit);
- Settings overview (own JS + CSS): 10,333 → 10,291; Settings section (own JS + CSS): 33,631 → 33,590.

The snippet and the context cost the shell about 36 B. It pays for them by moving its own scoped rules to utilities the global stylesheet already has: `grid gap-8`, `x-large:items-start`, `w-full max-w-(--manuscript-width)`, `x-large:hidden` for the Back link, and `hidden`/`flex` with `x-large:flex` for the aside. Only the sticky position and the two-pane columns stay scoped.

## Tests

- **Unit:** `overview/OverviewScreen.test.ts` renders the Overview inside the shell and checks the DOM order (search, Needs attention, Start here, the list, Changed from default) and that the list is the shell's, every screen in navigation order; the Overview alone renders no list. It fails without the Overview's change.
- **e2e:** `e2e/settings-overview-narrow.keyboard.test.ts`, by keyboard alone with axe. At 390 px: one list on screen, DOM order and top-to-bottom order both search, Needs attention, Start here, the list, Changed from default; Tab from the search box reaches them in that order; no horizontal scroll; the list opens a screen and Back returns to the same order. At 1366 px: the list is the left pane and Tab reads it before the Overview. On main the 390 px test fails: the list comes right after the search box.

## Not done here

- **Status badges on the list** stay out, as X-settings-find decided: the shell has no status data on first view.
- **`e2e/settings-find.keyboard.test.ts`'s header** still says the phone order is deferred to X-field-layout. That spec is outside this slice's owns; the runner can drop the sentence in any later slice that touches it.
