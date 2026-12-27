# UI kit

A complete interface without a product: the frame, the parts, the behavior and five skins. It is made to be handed to a coding agent that builds another app.

## Hand it over

1. Unzip this folder next to the other app, or inside it as `design-kit/`.
2. Give the agent this task:

> Read `design-kit/START-HERE.md` and follow it. Give this app the UI and UX of the kit, with all five skins, the 30 palettes and the Appearance settings. Use this app's own name, logo, sections and data. Leave nothing of the sample app behind.

3. Add what only you know: the app's name, its logo files if there are any, its sections in order, and its most important page.

## Look at it first

Open `preview.html` in a browser. It is the sample app in one file, with made-up data. Try Settings, Ctrl+K, `?` and a right-click.

To run it from the source: `npm install`, then `npm run dev`.

## What is inside

| Path | What it is |
| --- | --- |
| `START-HERE.md` | The order of work and the rules for the agent |
| `CHANGES.md` | What is new, for an app that already uses an earlier version |
| `docs/` | Principles, layout, skins, parts, behavior, wording, acceptance list |
| `ui/` | The kit itself: React components, TypeScript, plain CSS. Copy this into the app |
| `sample/` | A small app made only from `ui/`. It shows how the parts fit together |
| `tokens.json` | All colors, for an app that is not written in TypeScript |
| `screenshots/` | What each page and each skin should look like |
| `tools/` | A contrast check, a screenshot script and the export of `tokens.json` |

## Good to know

- It needs React 19 and was checked in Chromium only. It uses recent CSS (anchored popovers, styled drop-downs, container queries), so check Safari and Firefox if the app must support them.
- On a page without the kit's components, only the class names and `data-` attributes matter. `docs/parts.md` says more.
- The logos and pictures in `sample/brand/` are placeholders.
- There are no other dependencies: no UI library, no icon package, no fonts to load.
