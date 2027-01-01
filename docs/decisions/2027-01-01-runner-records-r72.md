# Runner records r72 decisions

The owner asked how to save usage and time without losing quality or features, and then: "Go with your recommendations." The decision is `docs/owner-decisions.md` §2.150. This file has how it's carried out.

## Idle times
- **Nothing planned, two looks a day.** `cadence_hours` in runner-state's `state.json` is 12 then, and 3 as soon as something is built, reviewed or run. The watchdog reads it. Without the field, or with any other value, its old limits hold.
- **testerbox's session** checks its inbox twice a day until the next entry, in place of a watcher that woke it every two hours.

## 1.1's screens
- **Sonnet builds UI-4 to UI-9 and UI-11,** in three sessions: UI-4 with UI-5, UI-6 with UI-7, and UI-8, UI-9 and UI-11 together. Each pull request gets a fresh Opus review.
- **Opus keeps** UI-0 to UI-3 and UI-13, which the other screens rest on or which judge them, UI-10 (the content filters) and UI-12 (sign-in, first setup and Settings' security pages).
- **If one of Sonnet's screens needs a change to how a password, key, login, consent or approval works,** that part stops and goes to Opus.

## Open-source parts
The owner also asked whether ready-made libraries could save building time. Most of the large parts are ready-made already: search, the database, the web server, encryption, the charts of long series and the long lists. For what's left:

| Part | Decision |
|---|---|
| **bits-ui** (MIT, in the app already, used for 4 kinds of part) | Yes: UI-3 takes the right-click menu, command palette, select, combobox and tabs from it. They come with keyboard and screen-reader behaviour |
| **shadcn-svelte** (MIT, built on bits-ui) | Only as a starting point for a single part the kit lacks. Its looks aren't the kit's |
| **cargo-nextest and a faster linker** | A trial, X-ci-nextest. The Windows test jobs take 19 to 41 minutes |
| **svelte-querybuilder** (MIT) for the rule builder | No: version 0.2.0, and the kit has its own design for it |
| **Whole libraries for Stremio and Lemmy** | No: each is a few web requests, less code than fitting a library |

Every new library still passes the size limits, the licence check and a review.
