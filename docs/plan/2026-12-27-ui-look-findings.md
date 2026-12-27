# What the first look at the new design taught (UI-look)

Branch `slice/UI-look`, not for merging. Pictures: `web/e2e/look/`. The plan is `2026-12-27-v1.1-new-design.md`; numbers in brackets are its rulings.

## Sizes
Compressed (gzip), bare Search page, measured on a normal build with the size check's own file list.

| | 1.0 (the size check's last record) | Look |
|---|---|---|
| First load: page, scripts, styles, Latin font | 80.8 KB | **94.6 KB** of 100 |
| of it scripts | 43.4 KB | 50.9 KB |
| of it styles (Modern, and still all of daisyUI) | 19.8 KB | 21.9 KB |

- The rest of the growth over 1.0 isn't split up: the two columns were measured with different builds.
- Other skins, a file each: '90s Retro 3.1 KB, Retro-Futuristic 1.6, Futuristic 1.4, Minimalistic 0.8. Search's own styles: 4.2 KB, after the first drawing.
- `npm run size:ci` stops before it measures: its guard finds the theme picker's part importing the Appearance screen. Not fixed.
- The files hold only the kit's rules that our markup uses (103 of its 396 classes), so they grow with each page.

## How the kit's rules stay off unmoved pages
`web/scripts/kit.mjs` compiles the kit's unchanged styles. A selector with no class gets a scope of no weight: inside `.kit`, outside `.legacy`. All of it is one cascade layer between Tailwind's base and its utilities. One unmoved page (Settings, General) was looked at and is unharmed; the others weren't.

## The kit's 40 sets of colors
39 pass every gate. **Modern's own light set misses:** its orange on the page is 4.16:1, and text needs 4.5. It shows "Below AA" in Appearance.

## What the plan has wrong or leaves out
1. **Names collide** (7). `--border` is a color in the kit and a width in daisyUI; `.badge`, `.avatar` and `.progress` are daisyUI's too. They have a `k-` name until daisyUI goes.
2. **A feature's old stylesheet beats the kit** wherever it still sets the same thing, because it's in no layer. Each slice must delete its page's old sheet.
3. **What scrolls.** The kit scrolls `main`. Lodestar's long lists, pinned bars and Back's place are built on the window's scroll. The look keeps the window and pins the bars; it looks the same.
4. **Density isn't the same thing.** The kit's is row padding (compact, comfortable, spacious); ours picks a view (compact, comfortable, cards). The look keeps ours. Needs a ruling.
5. **The account has no field** for skin and text size. They are in the browser here. Colors need no change: the server takes any theme id.
6. **Text size needs `rem`.** The type tokens were in px; the look changes them.
7. **Fixed frame colors.** '90s Retro and Futuristic keep navy and neon in the dark whatever the palette. Modern's dark navy is replaced by a slightly darker tone of the palette in the look; the kit doesn't do that.
8. **The filter column has no room** beside the rail and the details. It's a button with a wide panel, and the types are tabs. The tabs ask for the counts with every search, on phones too, where 1.0 asked only on opening the filters.
9. **The query field on other pages** is a plain one without suggestions. The full one everywhere would put the editor on every page.
10. **Esc.** In 1.0 it closes the details. The kit leaves a docked panel open, so here Esc goes back to the row, and `i` or the button closes it.
11. **Skin files have no version in their name,** so an update could meet an old one in the cache. And the script before the first drawing changed, so the fixed hash in a test of `web.rs` has to follow.
12. **Icons.** The kit has none for a table or for compact rows; two are drawn in its style.
13. **The table** was wider than the page at 1440 px. Now its columns leave by its own width: trackers, versions, raw name, resolution and leechers, files and type, discovered. One that was switched on by hand can leave too, without a word about it.
14. **"Filters" meant two things.** The section in the rail is now "Rules"; its page still says "Filters" until the glossary changes.
15. **A skin's picture in the top bar** ran under the menu. It has the free room between search and widgets now, and is gone where there is none.
16. **A skin beside a palette that isn't its own** looks half of each. Each skin's card offers "Use its own colors".
17. **Four views are too many buttons for a phone:** under 480 px they are one menu.

## Left for later
- **Frame:** the tray, right-click menus, the kit's tooltips and Undo message, `r` and `t`, the collapsed menu bar, arrows to top and bottom, attention numbers in the rail. The bell lists only this visit's messages. The static page before the scripts has the sections without icons.
- **Search:** the views' settings and several sort keys, tabs in the details panel, the cards view, Builder, Natural phrasing, Syntax, the column chooser, the empty and error states: they work as before but still have today's parts inside.
- **Appearance:** the editor for custom themes and "another theme in the dark" are today's, behind a fold.
- **Home** is a placeholder.

## What was checked
- axe on Search with details open: no findings in all five skins, light and dark (Riverstone).
- No sideways scrolling at 320, 390 (125 % text), 768 (125 %), 1024, 1440 (125 %) and 2250 px, Futuristic only.
- The table doesn't scroll sideways from 320 to 2250 px, with the fixtures' short names.
- A skin survives a reload; a dark palette turns the page dark.
- Before the runner's second round, and not run again since: existing browser tests, five Search files: 54 of 60 passed. Of the six, three look for controls that moved, two expect Esc to close the details, one timed out and passed alone.
- A wider run (459 tests) was stopped after about 138: too slow. Its failures weren't all read; those read were old measurements or test pages missing from the build.
- Unit tests (also before that round): 101 of 5,266 fail, in 19 files, nearly all about the frame, toolbar, Appearance and themes. Not every one was read.
- The type check fails only in three test files. The lint ban on fixed sizes and hex values fails, mostly on the compiled kit files.
- **Not checked:** Chinese in pictures, forced colors, reduced motion, very long and right-to-left names, a real server, Firefox and Safari. Appearance had no axe run.

## Size of the slices
Estimates, in changed lines without generated files and pictures. The look itself is about 4,600 for parts of UI-1, 2, 4 and 5, without tests.

| Slice | Lines | |
|---|---|---|
| UI-1 | 1,500 | plus the two account fields in the server |
| UI-2 | 2,500 | two PRs: the frame; tray, palette and keys |
| UI-3 | 3,000 | the largest risk; two or three PRs |
| UI-4 | 3,000 | two PRs: page and list; table, cards and states |
| UI-5 | 2,000 | |
| UI-6 | 1,500 | |
| UI-7 | 3,000 | two PRs |
| UI-8 | 2,500 | two PRs |
| UI-9 | 1,500 | |
| UI-10 | 3,500 | three PRs: builder, Filters, Alerts |
| UI-11 | 3,500 | two or three PRs; the form engine stays |
| UI-12 | 2,000 | |
| UI-13 | 2,000 | mostly removals, tests and pictures |
