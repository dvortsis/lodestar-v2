# X-dra-results-rows decisions (#PR)

Design review DR-a-19 (important), DR-a-10 and DR-a-11 (polish), from `docs/review/v1/early/findings.md`: search rows and the drawer at 1024 px. Step 0 and the runner's go by message. The runner granted `web/src/lib/features/detail/DetailHostBody.svelte`, `web/src/lib/features/detail/host.css` and new cases in `web/e2e/search-results-adaptive.routes.test.ts`.

## DR-a-19: the x-large overlay keeps the list readable (§10.15)
- **Measured on `main`:** at 1024 px the results column is 688 px, and the 560 px overlay covered all but 128 px of it. It started at the grid's top, so it also covered the toolbar's count and every control (sort, view, Select, Create alert, More).
- **Both of the review's options (runner's ruling):** each fixes only one of the finding's two defects.
  - **The panel ends at the drawer's edge** (`results.css`): while an overlay drawer is open, `.rp` takes `padding-inline-end: var(--drawer-overlay-width)`.
    - The rows are container-queried (`row.css`), so they drop to their own ≤480 px tier. Titles end in an ellipsis inside the visible strip, and facts drop whole, instead of being sliced by the drawer.
    - No scrim: the rows beside the drawer stay clickable.
    - The index banner in `.rp` wraps into the strip too.
  - **The overlay starts below the toolbar** (`host.css`, with `--detail-overlay-top`):
    - `DetailHostBody` measures the toolbar's bottom against the grid, next to its existing grid measurement.
    - It sets the variable on mount, before observing, so an open drawer never paints at the grid's top first.
    - One ResizeObserver watches the grid, `#results` and the toolbar's **border box** (the toolbar mounts lazily). So a wrap or a mount moves the drawer's top before the next paint.
    - Not a fixed offset: the toolbar wraps.
- **x-large only** (`data-mode='overlay'`), as the finding and the go named. The large range (640–1023, the 480 px `narrow` overlay) also covers its toolbar's end; that's a candidate follow-up, not this slice.

## DR-a-10: narrow rows give the title the width (§10.4)
- At 390 px, a fine pointer held a 52 px action column plus a 12 px gap for actions that show only on hover or focus.
- **Fine pointer, row ≤480 px (the existing container tier):** the actions leave the flow.
  - They lie over the row's end (`position: absolute`) on `--color-base-200`, the page surface Search's rows sit on. Only Search rows have actions.
  - Hover, keyboard focus inside the row, or selection shows them, through the existing rules.
  - Contrast is the row's own: the same ink on the same surface, light and dark. axe passes at 390 px in Riverstone light and dark.
- **Coarse pointer:** unchanged, in flow and always shown (§10.4: always on touch), so the title ends before them.
- Wider rows are unchanged.

## DR-a-11: a never-scraped row says which fact is missing (§10.12)
- **The seeders arrow before the "—", at every density and width.** This is the review's first option.
- The planned "— seeders" in the wide comfortable row was dropped. The never-scraped element must stay exactly "—", with the accessible name "Never scraped": §10.12's "—" in its labelled place, and what Discover's own test (`DiscoverPage.test.ts`, another feature's file) checks. One rendering everywhere is also smaller. No new strings.
- Screen readers still hear "Seeders: Never scraped", and only that; the arrow is `aria-hidden`.
- Discover and Alerts share `ResultRow.svelte`, so they get it too.

## Size (a runner call under owner-decisions §2.26)
- Three lazy budgets sit exactly at their limits on `main`. After one trim round (shorter selectors, no surface variable, a smaller measuring function), this slice adds:
  - `Search results (lazy)` +85 B: the panel rule and the row's narrow-tier rule;
  - `Detail drawer (own JS + CSS)` +115 B: the toolbar measurement and the overlay's top;
  - `Alert route (own JS + CSS)` +61 B: the shared row's CSS and arrow.
- First-view bytes are unchanged.

## Tests
- `ResultRow.test.ts`: the arrow before a never-scraped "—", in both densities, with its accessible name.
- `e2e/search-results-adaptive.routes.test.ts`:
  - at 1024 px, the drawer starts at the toolbar's bottom, and the count and every visible control are uncovered;
  - each row ends at the drawer's edge with an ellipsis, and no fact is cut;
  - the drawer follows the toolbar across 1365 → 1024 px, and when it grows while open with the results column held still (a tall rail), within two frames;
  - at 320 and 390 px with a mouse, the text column reaches the row's padding, and focus and hover show the actions inside the row;
  - at 390 px under touch, the actions stay in flow and the title ends before them;
  - a never-scraped row shows the arrow before "—" at 390 and 1366 px.
- Each change fails a test when taken out, checked here:
  - the overlay's top rule;
  - the panel padding;
  - the fine-pointer rule;
  - the arrow;
  - the toolbar's own observation.
