# Notes on `src/app.html`

These notes were comments in `src/app.html`. HTML comments ship in every first load, so they live here instead (X-search-chunk-retry; the first load's byte budget is §10.1). Each heading names the element the note describes.

## `<head>`, before `<title>`: why there is no font preload

No font preload: it competes with the scripts and CSS that paint the page, and took the mobile LCP from 2.4 s to 2.7 s (§10.1). The font is fetched when the first layout of text needs it or the boot script below asks for it (`document.fonts.load`), whichever comes first, and swaps in (font-display: swap); see docs/decisions/2026-10-22-W9.md.

## `<body>`, before `<div id="boot">`: the first-paint shell

First-paint shell. With ssr off, nothing would paint until the Svelte runtime, kit and app chunks have run, so LCP would grow with them (§10.1). This markup paints from HTML and CSS alone: the skip link, the top bar's brand and links (real anchors, which kit's router takes over once it starts) and, on /search, the page heading. When the app mounts, lib/shell/Shell.svelte moves #boot-header into its own header slot and removes #boot in the same task, so nothing moves. It mirrors lib/shell/TopBar.svelte; the guard test e2e/boot-shell.routes.test.ts fails if the two drift. English only: the script below drops it when the app will show another language (same rule as lib/i18n/locale.svelte.ts) and on the sign-in screens.

## `<main id="boot-main">`, before `<div id="boot-h1">`: the /search heading and query bar

/search only (the script below unhides it): the page heading and the query bar, box for box as routes/search and features/search/query/QueryBar.svelte draw them, so the bar is the first paint, not a late LCP. Inert: the app's own bar takes typing.

## The boot script at the end of `<body>`: the nav waits for the UI face

When the shell stays and the Latin face of Atkinson Hyperlegible Next isn't loaded in this document yet (most full loads, briefly, even with the file cached), the script sets `opacity: 0` on `#boot-header nav` and shows it once, whichever comes first: when the face has loaded (`document.fonts.load`) and the nav's own layout shows the swap, meaning the nav's start (after the brand) and every link's width have left the fallback sizes the script measured as it set the hold (with the face taken out of the bar row's font stack for that one read, so a face the first layout already used isn't taken for the fallback), and that layout has then held still for a frame; two frames after a failed load; after 2 s (the same cap as WelcomePage's font wait, armed first); or when focus lands in the nav. The labels narrow when the face swaps in, which moved the links (a layout shift); held transparent, the nav takes the move undrawn and keeps its laid-out place (e2e/shell-nav-cls.routes.test.ts checks that no shift is counted). Opacity, not visibility, so the Main landmark and its links stay in the accessibility tree, focusable and clickable (W9). See docs/decisions/2026-12-09-X-shell-nav-cls.md.
