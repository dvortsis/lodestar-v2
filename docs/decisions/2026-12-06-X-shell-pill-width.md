# X-shell-pill-width decisions (#1341): reserve the status pill's width

From runner blocker B-9: the boot-shell layout-shift guard (limit 0.001) measured 0.00086 (en) and 0.00094 (zh) on main, and one CI run reached 0.0010049.

- **Where the shift came from (main, per element, three runs):**
  - en: 0.000725 from the top bar's right group (the pill and the palette button), 225 → 297 px wide when the live pill replaced the stand-in; 0.000135 from four nav links resizing by 1 to 6 px.
  - zh: all of it (0.00094) from the right group, 205 → 298 px.
- **Fix:** both pills (`TopBar.svelte` stand-in and `StatusPill.svelte`) carry the class `pw`, a rule in `app.css`: `min-width: 200px` from 640 px (`large`) up. The live pill's usual width is about 193 px (en) and 194 px (zh) at 1024 and 1366 px, so nothing moves. Wider states (with fleet counts) still grow past it.
- **Runner-accepted refinement of the design-tokens contract** (`docs/design-tokens.md` §7, new row): the width is a class in `app.css`, not a `--pill-w` token. A token with `large:min-w-(--pill-w)` measured +24 B of first load; the plain class measured +11 B. The rule uses `@variant large` (as `appearance.css` and `bar.css` do), so it follows `--breakpoint-large` and can't drift from the pill text's `large:not-sr-only`.
- **Measured after:** CLS 0.000135 in en (the nav links only) and 0 in zh, six local runs each (CI's `layout-shift-sources` attachment on this PR is the CI check; CI's CJK glyphs differ from local ones, and the reserve leaves about 6 px over the live pill's 193/194 px). `boot-shell.routes.test.ts` now asserts below 0.0005 for the swap tests in both languages (the sign-in screens keep the 0.001 guard). The pill's width is the same before and after the swap (`status-placeholder.routes.test.ts`).
- **Known and left:** the en nav-link shift (0.000135, static boot-header links against the app's) is below the target and sits in `app.html` and the chrome, outside this slice.
- **Scope:** `web/src/app.css` and `docs/design-tokens.md` were granted by the runner at step 0 (2026-12-06).
- **Wording unchanged:** "Crawler status" / 爬虫状态… stay; "Status" / "状态" saved no bytes.
- **Size limit (runner §2.26, 2026-12-06Z):** the "CSS" entry in `web/.size-limit.mjs` goes from 19,820 B to 19,824 B, measured with `npm run size:ci` (+4 B): the stand-in pill's reserved width (CLS margin, B-9). The rule compiles to `@media (width>=640px){.pw{min-width:200px}}`; the class was shortened from `.pill-w` (3 B) and no existing generated `large:` utility offers a width. First load (Total) is +8 B (87,286 → 87,294). Lighthouse total-byte-weight: the gate passed on CI for this change (its logs print no absolute figure); X-first-view-headroom wins the bytes back.
