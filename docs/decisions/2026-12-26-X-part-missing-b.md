# X-part-missing-b decisions

The rest of X-part-missing: Filters, Companions, Workers, the places that need only the catch, and a check that finds the next one. For 1.0 (runner, 2026-12-26).

- **Panels show the line in their place:** seven in a companion's row, and Rule packs in Filters.
- **Dialogs and drawers that a press opens say so in a message,** and the press can be repeated: Workers' drawer and four dialogs, a companion's Update and Remove, Filters' "Add exception" and "Reveal name", and Updates' Roll back.
- **Settings' questions** (discard, remove, clear, switch channel and the like) count as closed unanswered if their dialog can't load, so nothing is sent, and the message says why nothing happened. Leaving a screen with unsaved changes goes on with a full page load instead, and the browser asks.
- **First-run setup:** Continue stays on the step and says so, and a second press tries again.
- **No message without a press.** A torrent list that couldn't fetch the download client's part ahead used to say "Couldn't get the magnet link."
- **Only the catch:** the shortcut and palette commands, live updates in a settings form, and what Settings' search loads ahead. Each has another way on the page.

## The check

`web/src/lib/ui/part/loads.test.ts` reads every `import()` in the app and fails on one that nobody catches. Six files are caught where it can't see it; they're listed there, each with where. It can't follow a function that only hands the promise on (`load: () => import(…)`): its caller has to catch.

- **Owns:** the paths of its entry in `runner/slices.yaml`, its plan entry and placement, this file.
