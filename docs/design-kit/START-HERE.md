# Start here (for the coding agent)

You are giving an app the UI and UX of this kit. The kit is the authority on how things look and behave. The app is the authority on what things are.

## What to take, and what not

- **Take:** everything in `ui/`, the page layouts in `sample/`, and the rules in `docs/`.
- **Don't take:** the name "Your App", the pictures in `sample/brand/`, the data in `sample/data.ts`, and the sections of the sample (Library, Sources, Rules, Tasks). They only show patterns.
- **Never invent** facts for the interface: no made-up counts, states, users or progress. Every number and state on the screen comes from the app.

## Read in this order

1. [docs/principles.md](docs/principles.md): the ideas behind every decision. Short, and it decides what the other files don't cover.
2. [docs/layout.md](docs/layout.md): the frame, page types and widths.
3. [docs/skins.md](docs/skins.md): how skins and palettes work, and how to add your logo.
4. [docs/parts.md](docs/parts.md): which part to use for what.
5. [docs/behavior.md](docs/behavior.md): keyboard, menus, selection, loading, dialogs, progress.
6. [docs/wording.md](docs/wording.md): how the interface speaks.
7. [docs/acceptance.md](docs/acceptance.md): what must be true at the end.

Look at `screenshots/` too, and at `preview.html` in a browser if you can drive one.

If the app already has an earlier version of this kit, read [CHANGES.md](CHANGES.md) instead of starting over.

## Which way to go

| The app | Do this |
| --- | --- |
| New, or React without a design system | Copy `ui/` to `src/ui/`, unchanged. Build pages like those in `sample/` |
| React with a UI library | Copy `ui/`. Move one page at a time to it, and remove the library when nothing uses it. Don't mix two sets of buttons on one page |
| Vue, Svelte, server-side HTML and so on | Take `ui/styles/` unchanged: it only needs the class names and `data-` attributes. Rebuild the components with the same markup. `preview.html` shows the finished DOM, `tokens.json` has the colors. Rebuild the logic of `ui/skins.ts` and `ui/palettes.ts` exactly |
| Native, no web view | Use `tokens.json`, `docs/` and the screenshots. Keep the sizes, the order and the behavior |

## Order of work

1. **Map the app.** List its sections, its things (the nouns), its long-running work, and what can be lost for good. Decide the page type of each section with the table in `docs/layout.md`. Write this map down before you write code.
2. **Copy `ui/`.** Set `STORAGE_PREFIX` in `ui/skins.ts` to a short name of the app. Import `ui/styles/index.css` once, before any style of the app.
3. **Apply the appearance before the first drawing.** Copy `sample/main.tsx`. Without this the page flashes in the wrong colors.
4. **Build the frame** with `AppShell`, as in `sample/App.tsx`. Give it the brand, the sections and the address of the current page. Leave out what the app has no use for: `widgets`, `switches`, `tray`, `inspector` and most others are optional.
5. **Add the Appearance page.** It is one component, `AppearanceSettings`. Check all five skins now, while there is little to fix.
6. **Build the most important page** completely, with loading, empty, error and full states. Then the others.
7. **Add the behavior**: shortcuts, right-click menus, tooltips, undo.
8. **Check** with `docs/acceptance.md`, and fix what is off.

## Rules that must hold all the time

1. One tree of components for all skins. Never write `if (skin === ...)` in a component. A skin is CSS only.
2. Colors come from tokens such as `var(--accent)`. No fixed color in a component or in the style of a page. The only exceptions are the art of a skin in `skins.css` and `home.css`, and text that lies on a picture.
3. Any palette must work with any skin, so test new styles with a light and a dark one.
4. Reuse a class from `ui/styles/` before you write a new one. A new pattern goes into the shared files, not into the style of one page.
5. Keep the order of the imports in `ui/styles/index.css`. Later files override earlier ones on purpose.
6. The layout of a page follows the width of its canvas (`@container canvas`), not of the window. The frame itself follows the window.
7. Every control can be reached and used with the keyboard, has a name, and shows its focus.
8. If the app needs something that the kit lacks, build it from the kit's tokens and from the nearest pattern, and say in your report that you added it.

## Put this into the app's CLAUDE.md

```
## UI
- The design system is in src/ui (components) and src/ui/styles (CSS). Read design-kit/docs before changing a screen.
- Skins are CSS only. Components never ask which skin is active. Colors only from tokens.
- Page layouts use @container canvas. Check 320, 390, 768, 1440 and 2250 px, and one light and one dark palette.
- Delete erases, Remove takes out, Clear empties a list, Deselect unticks. Never "Discard".
- Undo beats a question. Ask only before something is lost for good.
- Every number, state and progress bar shows something that the app really knows.
```

## Files that the frame depends on

`ui/components/AppShell.tsx` mounts the right-click menus, the tooltips and the protection against double clicks by itself. Don't mount them again. An app without `AppShell` (a sign-in page, for example) has none of them until it mounts `ContextMenuHost`, `Tooltips` and `useSingleOpening`.
