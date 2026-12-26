# X-part-missing decisions

Most of the app loads on demand. When a part couldn't load (a dropped connection, a server updated since the tab was opened), its place stayed empty or grey for ever, or a press did nothing. The runner placed this slice for 1.0 (2026-12-26).

- **One line, in the search bar's words:** "This part of the page couldn't load. Reload the page and try again." There is no second wording. It stands where the part would, under the part's heading where the page has one (`web/src/lib/ui/part/`).
- **A press gets a message** (a toast): the screen's own where it has a true one ("Couldn't get the magnet link."), else the same words. It shows once, however often the button is pressed.
- **The words are fetched ahead,** by the shell right after it starts, so they are here when the network isn't.
- **Said once.** When several parts fail together, a screen reader hears the first line only. Every place still shows its own. One line for a whole screen wasn't simple, so it isn't built.
- **No line where nothing is missing:** Adult details, Identified as, Differences and the per-worker tables say so only when the server sent something to show there.
- **Only no error, and no line:** a row's actions (the drawer has the same), Help's "What's this?" buttons, the search bar's stylesheet, the live banner, the list's shortcut keys.

## Restart

- **The "Restarting…" page is fetched as soon as a change waits for a restart,** while the server is still up. It was fetched when the server was already going down. If it could never load, the line shows in the tray's place.

## The menu on a phone

- **If the full header can't load, the line shows under the static one,** where its links are behind a menu that is only a picture (below 1024 px, and above it with large text). Nobody has to press anything, so the keyboard and screen readers get it too. Where the links have room, nothing is said.
- **A press on that menu also reloads the page, if the server answers.** Only a press does that, so it can't loop. With the server down the page stays, with what it shows: the browser's own "offline" sign can't tell.
- **Without the header or the toasts no message can show,** so a press that fails shows the line at the top of the screen instead.

## When a part can load after all

Newer browsers (Chromium 158) fetch a failed part again; older ones keep the failure until a reload. The line doesn't count as the part, so the part is asked for again the next time it's wanted: Table, List and Table brings the table back.

## Tests

`web/e2e/parts-missing.routes.test.ts` has a row per place and fails that one part: no uncaught error, the line or message shows, a new search still works. The step that approves a listener has a unit test, and so have Adult details and Identified as.

Insights' guard against a line where a page has no figures per worker is only by reading: the page starts afresh for each stage, so no test could make it fail.

## Left for X-part-missing-b

Filters, Companions, Workers, the places in Settings and Insights that need only the catch, and a check of the source that finds a new load without one.

- **Owns:** the paths of its entry in `runner/slices.yaml`, its plan entry and placement, this file.
