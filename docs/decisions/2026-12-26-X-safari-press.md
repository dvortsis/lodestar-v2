# X-safari-press decisions

Safari doesn't focus a button that is pressed. Focus goes to the nearest parent that can have it, `<main>` as a rule. Code that takes the pressed button to have the focus then does the wrong thing. Found while reviewing X-va-search-bar-open; the runner placed this slice for 1.0 (2026-12-26).

- **Pressing the button of an open popover closes it** (`Popover.svelte`: Syntax, "What's this?" and the shared Table's column chooser, which no shipped screen shows yet). The focus that leaves the panel for `<main>` closed it, and the click that followed opened it again. While a press on the popover's own button is under way, until its click, leaving focus no longer closes the panel. Tab out of the panel still does, and so does a press that is let go elsewhere.
- **"Change" on a shortcut stops listening at a press elsewhere** (`ShortcutsField.svelte`), not only when the button loses focus. Otherwise the next key typed became the shortcut. A finger that scrolls doesn't end it. A refusal under a row stays until the click, so its line going away no longer moves the button being pressed: at 390 px that press was lost.
  - **Left as it is:** at 768 px the rows below still move up a little at the press. A press on the very top edge of the next button can miss it.
- **Tested by imitation, in Chromium** (`web/e2e/support/safari-press.ts`). CI's Playwright image may well have WebKit, but on Linux WebKit does focus a pressed button (`HTMLFormControlElement::isMouseFocusable`), so these tests would pass there without the fixes. Nobody has tried them in a real Safari yet.

## Four things from the review of X-va-search-bar-open

- **"Builder" starts where the field's text does,** at every width (4 px further in).
- **A search takes away "This part of the page couldn't load".** The part has nothing to do with the search that worked.
- **Two lines got tests of their own:** Enter asks again for an editor that couldn't load, and the panel button pressed last wins in Safari too.
- **The pictures of the empty Search page from 768 px up, and the theme set's, are drawn anew.** They still lacked Builder and Natural phrasing, as a small change on a large picture stays under the comparison's tolerance.

## A part of the shell that can't load is no uncaught error

A browser test of the search bar turned red in CI on errors of the shell: nine of its on-demand parts had nobody to catch a failed load.

- **Each is caught where it starts,** and the page goes on without it: the sign-in handler, the saved language, the full header, the toasts, the error screen fetched ahead, the pill's progress and restart facts.
- **The palette and the overflow menu ask again** at the next Ctrl+K, hover or press. A palette that couldn't load no longer counts as open, unseen.
- **`web/e2e/shell-parts.routes.test.ts` fails each part in turn.** The search bar's tests now fail only the part they're about, with the same helper (`web/e2e/support/chunk.ts`), not every script on the page.
- **Left as it is:** if the full header can't load, the static one stays, with its links but without the status, the palette and, on a phone, the menu, until a reload. Nothing says so.

## Left for after 1.0 (X-focus-nowhere)

Someone who presses with the mouse and goes on with the keyboard or a screen reader starts from `<main>`, at the top of the page. Nothing is stuck. All from reading the code. One shared helper for "focus is nowhere" that counts `<main>` as well as `<body>` would cover most of it.

- **Focus given back to `<main>`, not to the button,** when something opened from code closes: `ui/overlays/Modal.svelte`, `ui/overlays/Drawer.svelte` without a return target of its own, `filters/flows/ChangeDialog.svelte`. The same after a popover is closed by its button.
- **A popover inside a dialog would close as it opens.** No screen has one today.
- **Focus moved only when it is on `<body>`,** after the pressed button is gone: Filters and Blocklists after a change, Logging's files and banners, Jobs, Insights' Undo line, the companion chip, Search's filter chips. Likewise Logging's presets, which take focus back only if they still had it.
- **Settings' select and switch fields:** a check that waits for the field to lose focus may only run at Save.

- **Owns:** `web/src/lib/shell/{Shell,Chrome,TopBar}.svelte`, `web/src/routes/+layout.ts`, `web/e2e/shell-parts.routes.test.ts`, `web/e2e/support/chunk.ts`, `web/src/lib/features/search/query/{QueryBar,Live}.svelte`, `web/src/lib/features/search/query/engage-again.test.ts`, the Search pictures, `web/src/lib/ui/overlays/Popover.svelte`, `web/src/lib/features/shortcuts/ShortcutsField.{svelte,test.ts}`, `web/e2e/safari-press.routes.test.ts`, `web/e2e/support/safari-press.ts`, `web/e2e/search-bar-open.routes.test.ts`, its plan entry and placement, this file.
