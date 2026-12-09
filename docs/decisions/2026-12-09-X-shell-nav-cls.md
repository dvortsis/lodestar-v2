# X-shell-nav-cls decisions

The top bar's destinations no longer shift at boot (runner records r16: about 9e-5 CLS at 1440 px under 4x CPU, on main too; §10.1 CLS). The cause was the font swap, not the shell: the static bar from `app.html` paints the five links in the fallback face (`font-display: swap`, no preload, `docs/decisions/2026-10-22-W9.md`), and when Atkinson arrives each label narrows by 1 to 5 px and the brand name by about 10 px, so the links move left. The fix needed `web/src/app.html`, outside this slice's owns; the builder, acting as runner, granted it at step 0 as a UX and performance call under `docs/owner-decisions.md` §2.26 (option A, `app.html` and `app-html.md`).

## The fix (`app.html`'s boot script)
- **The nav waits for the UI face.** When the static shell stays (English, not a sign-in screen) and `document.fonts.check` says the Latin face of Atkinson Hyperlegible Next isn't loaded, the boot script sets `visibility: hidden` on `#boot-header nav`. It's shown again, whichever comes first, when `document.fonts.load` for that face resolves or rejects, after 2 s, or at the first `keydown` or `pointerdown` (capture). The listeners are removed once it's shown. A face already in the cache shows the nav at once, untouched.
- **Why visibility.** The nav's box is still laid out, so the swap moves it while it's hidden, and Chrome doesn't count shifts of a box that isn't drawn. When it's shown, it's already in its final place. The brand isn't hidden: its text keeps its start and only narrows, which isn't a shift.
- **The 2 s cap is the same as WelcomePage's font wait** (`FONT_WAIT_MS` in `lib/features/auth/notice.ts`), so the two waits for the same face agree.
- **A key or pointer press shows the links at once,** so Tab reaches them and a click lands, as before; the existing "keyboard focus survives the swaps" specs in `e2e/boot-shell.routes.test.ts` press Tab right after the shell appears. Chrome doesn't count a shift within 500 ms of input.
- **Nothing else in the boot header changes.** The style is set through the CSSOM, which the CSP's `style-src-attr` doesn't govern (the pre-paint script does the same). The script's hash is derived from the built page, as before. No CSS was added, and no size-limit entry moved past its limit.

## Caveats
- **On a slow font the links are blank for up to 2 s** at the widths where the nav shows (x-large and up), and the nav landmark is out of the accessibility tree for that long. After the cap the links show in the fallback face and the swap shifts them as before, so CLS is only removed when the face arrives within 2 s, or after an input.
- **The font is requested by the boot script** (`document.fonts.load`) at the end of the body, instead of at the first layout of text. The stylesheet is render-blocking and comes first, so the first layout follows at once and the request moves by very little. It's still no preload in the head (W9).
- **A reveal by input more than 500 ms before the face arrives** leaves the swap's shift counted, as on main.

## Tests
- `e2e/shell-nav-cls.routes.test.ts` (core project, 1440 px):
  - The face held until the static bar is up: the links wait unseen, and no shift with a source in the nav when it arrives. Fails on main.
  - 4x CPU through boot (CDP throttling) until the app owns the bar and the face is in: no shift in the nav.
  - A face that never arrives: the links show by the cap and take focus.
  - A failed font request: the links show.
  - Tab before the face arrives (app scripts blocked): the links show and Tab reaches the first destination.
  - These ran only in CI: Playwright isn't installed where the slice was built.
- `lib/shell/boot-script.test.ts`: the hold, each way it ends (load, failure, the 2 s cap, a key or pointer press), that the listeners go once it's shown, and no hold when the face is already loaded.
