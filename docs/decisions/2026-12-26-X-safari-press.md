# X-safari-press decisions

Safari doesn't focus a button that is pressed. Focus goes to the nearest parent that can have it, `<main>` as a rule. Code that takes the pressed button to have the focus then does the wrong thing. Found while reviewing X-va-search-bar-open; the runner placed this slice for 1.0 (2026-12-26).

- **Pressing the button of an open popover closes it** (`Popover.svelte`: Syntax, "What's this?" and the shared Table's column chooser, which no shipped screen shows yet). The focus that leaves the panel for `<main>` closed it, and the click that followed opened it again. While a press on the popover's own button is under way, until its click, leaving focus no longer closes the panel. Tab out of the panel still does, and so does a press that is let go elsewhere.
- **"Change" on a shortcut stops listening at a press elsewhere** (`ShortcutsField.svelte`), not only when the button loses focus. Otherwise the next key typed became the shortcut. A finger that scrolls doesn't end it. A refusal under a row stays until the click, so its line going away no longer moves the button being pressed: at 390 px that press was lost.
- **Tested by imitation, in Chromium** (`web/e2e/support/safari-press.ts`). CI's Playwright image may well have WebKit, but on Linux WebKit does focus a pressed button (`HTMLFormControlElement::isMouseFocusable`), so these tests would pass there without the fixes. Nobody has tried them in a real Safari yet.

## Left for after 1.0 (X-focus-nowhere)

Someone who presses with the mouse and goes on with the keyboard or a screen reader starts from `<main>`, at the top of the page. Nothing is stuck. All from reading the code. One shared helper for "focus is nowhere" that counts `<main>` as well as `<body>` would cover most of it.

- **Focus given back to `<main>`, not to the button,** when something opened from code closes: `ui/overlays/Modal.svelte`, `ui/overlays/Drawer.svelte` without a return target of its own, `filters/flows/ChangeDialog.svelte`. The same after a popover is closed by its button.
- **Focus moved only when it is on `<body>`,** after the pressed button is gone: Filters and Blocklists after a change, Logging's files and banners, Jobs, Insights' Undo line, the companion chip, Search's filter chips. Likewise Logging's presets, which take focus back only if they still had it.
- **Settings' select and switch fields:** a check that waits for the field to lose focus may only run at Save.

- **Owns:** `web/src/lib/ui/overlays/Popover.svelte`, `web/src/lib/features/shortcuts/ShortcutsField.{svelte,test.ts}`, `web/e2e/safari-press.routes.test.ts`, `web/e2e/support/safari-press.ts`, that helper's use in `web/e2e/search-bar-open.routes.test.ts`, its plan entry and placement, this file.
