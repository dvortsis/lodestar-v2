# X-shell-nav-cls decisions

The top bar's destinations no longer shift at boot (runner records r16: about 9e-5 CLS at 1440 px under 4x CPU, on main too; §10.1 CLS). The cause was the font swap, not the shell: the static bar from `app.html` paints the five links in the fallback face (`font-display: swap`, no preload, `docs/decisions/2026-10-22-W9.md`), and when Atkinson arrives each label narrows by 1 to 5 px and the brand name by about 10 px, so the links move left. The fix needed `web/src/app.html`, outside this slice's owns; the builder, acting as runner, granted it at step 0 as a UX and performance call under `docs/owner-decisions.md` §2.26 (option A, `app.html` and `app-html.md`).

## The fix (`app.html`'s boot script)
- **The nav waits for the UI face.** When the static shell stays (English, not a sign-in screen) and `document.fonts.check` says the Latin face of Atkinson Hyperlegible Next isn't loaded in this document, the boot script sets `opacity: 0` on `#boot-header nav`. It's shown again once, whichever comes first: two frames after `document.fonts.load` for that face resolves or rejects, after 2 s, or when focus lands in the nav (`focusin`). The 2 s cap is armed before the font is asked for, and a flag makes the reveal run only once. `document.fonts.check` reflects this document, not the HTTP cache, so the hold runs briefly on most full loads, even when the font file is cached; a face already loaded in this document (as after a client-side navigation) leaves the nav untouched.
- **Why opacity, not visibility (rework after review).** The first version used `visibility: hidden`. That took the nav landmark and its links out of the accessibility tree, and out of hit testing, for up to 2 s on nearly every full load, which narrowed W9's recorded guarantee (`docs/decisions/2026-10-22-W9.md`: the navigation landmark exists before any key press) and lost a first click. With `opacity: 0` the landmark and links stay in the accessibility tree, focusable and clickable throughout; only their drawing waits. So the global `keydown` and `pointerdown` reveal listeners went too: a `focusin` on the nav covers the one case they served, a link focused while it's transparent (Tab, or the focus a press on a link gives).
- **Why two frames after the load.** The swap is laid out in the frame after the load settles. Revealing in that same frame would draw the links in the frame that moves them; one frame later they're already in place when drawn. That shifts of the transparent nav aren't counted is what the first e2e spec checks, in Chrome, on every CI run.
- **The 2 s cap is the same as WelcomePage's font wait** (`FONT_WAIT_MS` in `lib/features/auth/notice.ts`), so the two waits for the same face agree.
- **Nothing else in the boot header changes.** The style is set through the CSSOM, which the CSP's `style-src-attr` doesn't govern (the pre-paint script does the same). The script's hash is derived from the built page, as before. No CSS was added, and no size-limit entry moved past its limit. The brand isn't held: its text keeps its start and only narrows, which isn't a shift.

## Caveats
- **On a slow font the links are undrawn for up to 2 s** at the widths where the nav shows (x-large and up). They're still in the accessibility tree, reachable by Tab (focus shows them) and clickable. After the cap the links show in the fallback face and the swap shifts them as before, so CLS is only removed when the face arrives within 2 s.
- **The face is asked for by the boot script** (`document.fonts.load`) at the end of the body, as well as by the first layout of text that uses it, whichever comes first. The stylesheet is render-blocking and comes first, so the request moves by very little. It's still no preload in the head (W9).
- **Focus that lands in the nav more than 500 ms before the face arrives** shows the links early, and the swap's shift is then counted, as on main.

## Tests
- `e2e/shell-nav-cls.routes.test.ts` (core project, 1440 px):
  - The face held until the static bar is up: the nav is transparent while the Main landmark's links stay in the accessibility tree, and no shift with a source in the nav when the face arrives. Fails on main.
  - 4x CPU through boot (CDP throttling) until the app owns the bar and the face is in: no shift in the nav.
  - A face that never arrives: the links show by the cap and take focus.
  - A failed font request: the links show.
  - Tab before the face arrives (app scripts blocked): Tab reaches the first destination and the links show.
  - Shifts are read after two frames, draining the observer with `takeRecords`, so an entry made but not yet delivered still counts.
  - These ran only in CI: Playwright isn't installed where the slice was built.
- `lib/shell/boot-script.test.ts`: the hold (opacity, not visibility), each way it ends (load two frames later, failure, the 2 s cap, focus in the nav), the cap armed before the font is asked for, that it shows only once, and no hold when the face is already loaded.
