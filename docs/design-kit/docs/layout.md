# Layout

## The frame

```
┌──────────────────────────────────────────────────────────────┐
│ logo │ search (Ctrl+K)   │ status widgets │ account │ bell   │ top bar, 68 px ('90s skin: 104)
├──────┼───────────────────────────────────────┬───────────────┤
│ rail │ title, subtitle          page tools   │ details panel │
│ 232  │ tabs / menu bar                       │ 340 to 420    │
│  or  │ ─────────────────────────────────     │               │
│  72  │ canvas (the only thing that scrolls)  │               │
├──────┴───────────────────────────────────────┴───────────────┤
│ rows for background work (only while there is some)          │
├──────────────────────────────────────────────────────────────┤
│ short facts · switches                                       │ bottom bar, 40 px
└──────────────────────────────────────────────────────────────┘
```

- **Top bar:** logo, search, at most two status widgets, account menu, recent activity. While the menu bar of a page is collapsed, its menus stand here as icons.
- **Rail:** sections in groups with a line between them: daily work, then running work, then settings. A number in a filled circle asks for attention. A plain number only says how much there is.
- **Canvas:** `main` scrolls, not the window. On pages of results the title and the menu bar stay in view.
- **Details panel:** opens beside the list and never covers it in a wide window. The width can be dragged and is remembered.
- **Bottom bar:** short facts, then switches for the whole app. The last message stands at its end.
- **One polarity:** in a light palette the top bar, the rail and the bottom bar are all light. In a dark one all are dark. This holds in every skin.

## Widths

| Window | What changes |
| --- | --- |
| under 768 px | Rail is a drawer. Details cover the page. Only the ring of a widget is left. The bottom bar folds into "Summary" |
| 768 to 1199 | Rail is collapsed to icons by itself. A button overrides that and is remembered |
| from 1200 | Rail is open |
| from 1440, or 1240 with a collapsed rail | Details stand beside the page. Below that they cover it from the side |
| 1280 and wider, 900 px high or less | Short window: a lower top bar, no subtitle, tabs on the line of the title |
| from about 1700 | Words appear beside icons (`.wide-label`) |

Check 320, 390, 768, 1440 (at 800 px height) and 2250 px. A page must never scroll sideways. Only a table, a row of tabs or a row of filters may do that, inside its own box.

Pages use `@container canvas (width < 60rem)` and the like, because the rail and the details panel change the width of the canvas while the window stays the same.

## Page types

Choose one for each section. Don't invent a new one before you tried these.

| Type | For | Sample | Main classes |
| --- | --- | --- | --- |
| Home | What is new, what runs, what needs someone | `Home.tsx` | `.home-page`, `.home-hero`, `.next-step`, `.live-panel`, `.home-cards`, `.home-columns` |
| Results | Many similar items to find, compare and act on | `Library.tsx` | `.page-toolbar`, `.browse-results`, `LongList`, `.bulk-bar`, `.inspector-drawer` |
| Entities | A few to a few hundred things that each have a state and settings | `Sources.tsx` | `.entity-list`, `.entity-item`, `.meter`, `.entity-panel` |
| Rules | What the app does by itself, put together from parts | `Rules.tsx` | `RuleBuilder`, `.rule-card` |
| Queue | Work in an order: running, next, ended | `Tasks.tsx` | `.queue-status`, `.queue-list`, `.job-row` |
| List with a form | Short lists that people make themselves | `Saved.tsx` | `.section-columns`, `.panel-main`, `.member-list` |
| Settings | Everything that is set once | `Settings.tsx` | vertical `SectionTabs`, `.panel`, `.setting-rows`, `.form-grid` |
| Sign-in | Before the frame is there | `SignIn` in `Parts.tsx` | `.auth-gate`, `.auth-layout` |

### Home

In this order: the banner with one sentence and two buttons, one line for what needs someone, running work, three cards with numbers, then recent activity. Leave out a block that has nothing to say. The banner's picture has no background of its own, because each skin draws one behind it.

### Results

- First row: tabs for the kind of item, with counts. Second row: filters on the left, grouping and sorting on the right. Third row, only when needed: chips for the filters that apply, and "Clear all".
- Views: grid, gallery, list and tree. All of them share the selection, the active item and the keys. Offer only the views that suit the items: pictures need a grid, and records often only a list.
- A group heading has a check box, an arrow, the name, the count and a button that opens the group on a page of its own.
- Selecting items brings up a bar over the lower edge. It covers nothing that is needed, and moves nothing.
- The first line says how many items there are.

### Rules

A list of sentences, each with Edit, Turn off and Delete. New rule and Edit open the builder in place of the list. See "Rule builder" in `parts.md`.

### Entities

- The name has the first line of the row to itself.
- Everything else stands below it in columns, all on the bottom line of the row: where it belongs and its counts, how it stands, what can be done.
- Nothing moves when work starts or ends. A bar with nothing to show keeps its place as an empty one (`.meter[data-none]`), each row has a line for its state, and "+14" stands above the total on a line that is always there.
- Up to five counts fit one line. Where there is less room they stand three and two, never four and one.
- A problem may add a line, because it needs one.

Settings open below the row, not on another page. "View" offers Compact, Standard and Detailed.

## Spacing and sizes

- Spacing: 4, 8, 12, 16, 24, 32 px (`--space-1` to `--space-8`). Inside a group use less space than between groups.
- The padding of rows follows the density setting (`--density-pad`), so never set it to a fixed number.
- Controls are 36 px high, small ones 28 px at the least, and 44 px on touch screens (`pointer: coarse`).
- Corners: `--control-radius` for controls, `--panel-radius` for panels. An inner corner is never rounder than the outer one.
- Text: 1rem body, .875rem secondary, .8125rem small. Never below 12 px. Numbers use `font-variant-numeric: tabular-nums`.
- Sizes are in `rem`, because the text size is a setting (90, 100, 112 and 125 %).
