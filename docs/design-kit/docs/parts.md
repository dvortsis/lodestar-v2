# Parts

The page **Parts** in the sample shows most of them, and `sample/Parts.tsx` has the markup. Import everything from `ui/`.

## Which one for what

| Need | Use | Not |
| --- | --- | --- |
| Main action of an area | `.primary-btn`, once | Two filled buttons side by side |
| Other actions | `button`, `.quiet-btn`, `.link-button`, `.icon-button` with `aria-label` and `title` | An icon without a name |
| Action with variants | `.split-button` | A dialog that asks for the variant |
| One of many values in a bar | `PillSelect` | A bare `<select>` next to pills |
| Two to five views of the same list | `.segmented-control` with `aria-pressed` | Tabs |
| Different content in one place | `SectionTabs` | A segmented control |
| Several settings behind a button | `popover` with `.panel.browse-popover` | A dialog |
| Search in long choices | `.picker` in a popover | A drop-down with hundreds of rows |
| Filters that apply | `.filter-chips` with `.chip` or `.chip-pair` | Hidden filters |
| A state | `.state-pill[data-state]`: running, queued, paused, failed, succeeded | A colored dot alone |
| Something to notice | `.badge` with `-accent`, `-warning`, `-success` or `-info` | A badge on every row |
| A plain fact with an icon | `.tag` | A badge |
| Progress | `ProgressBar`, in a `.meter` with share and count | A spinner |
| A speed | `useSpeed` and `SpeedLine`, with the number in words beside it | A number that flickers |
| A long name with parts | `PathName` in a `PathNamesContext` | An ellipsis that makes two names equal |
| Extra details | `Hint`, the (i) button | A paragraph, or a warning behind an (i) |
| A question | `ConfirmButton`: the question takes the place of the buttons | `confirm()`, or a dialog for one row |
| A form of its own | `Modal` with `.app-dialog` | A page for three fields |
| After something that can be undone | `useUndoNotice` | A question before it |
| Waiting | `Skeleton`, `Working`, `WorkingBar`, `ReadStatus` | A spinner over the page |
| Many rows | `LongList` | Rendering thousands of rows |
| Work in the background | `Tray` with a `TrayRow` | A dialog that blocks the page |
| An order that people set | `.order-list` with drag and arrows | Only drag |
| Typing with suggestions | `SuggestField` | A drop-down with hundreds of rows, or a field that takes only exact words |
| Conditions, filters or automation that people make | `RuleBuilder` | A form with rows of drop-downs, or a text in a language of its own |
| Several things to clear or delete | `MarkBox` and `.queue-selection`, see `sample/Tasks.tsx` | A button for each row only |

## Rule builder

A rule reads from top to bottom in three steps on a line: **When** something fits, **Then** what happens, **Except** what is left out. `sample/Rules.tsx` is a complete page with it. The builder knows nothing about your app. You give it:

| Prop | What |
| --- | --- |
| `fields` | What a rule can look at: label, the word inside a sentence, icon, and text, choice, number (with units) or date. `suggest` returns values that fit the typed text, from memory or from the server |
| `palette` | Which fields stand at the side, under which headings |
| `actions` | What can happen, with one sentence each. `danger` returns the warning and the question when saving destroys something |
| `noun`, `example` | "item", "items", and what the empty field suggests to type |
| `count` | How many fit now, and a few of them. It is asked after a pause of 600 ms, and stopped when the rule changes |
| `search` | Finds single things to leave out. Without it there is no step "Except" |
| `work`, `onDraft`, `onSave`, `onClose` | The rule as it was and as it is now. Keep `work` above the page |

- Parts stand in groups: **All** (and), **Any** (or), **None** (nor). A click on the word between two parts changes it. Groups can stand in groups.
- Typing adds parts too: "500 mb" offers "Size is at least 500 MB", and a name offers that person. In a narrow window only typing is left, because there is no room to drag across.
- Below the steps the rule stands as a sentence, with the number of things that fit now. Lists of rules use the same sentence (`wordsOf`, `Sentence`).
- What is missing is said at the part itself, after the first try to save.
- `RuleDraft` is plain data and can be stored as JSON. Read a stored rule with `copyOf(root)`. `fits` checks one thing in the browser. A server needs its own translation of the groups and the eight ways to compare (`Op`).
- If a stored rule holds something that your version does not know, show it as read-only. Never open it with a part missing.

## Data

- `LongList` draws only the rows near the screen and works in a grid, a table and a tree. Give it `pinned`, the index of the active row, so that the focus is never lost.
- Tables: `.table-scroll.panel > table.data-table`. Text is on the left, numbers on the right with the same number of digits. Columns leave one after the other in narrow windows, least important first, and the details panel has them all.
- Counts use `shortCount` ("161.1K") with the exact number in the tooltip. Sizes use `formatBytes`, times `relativeAge` with `formatTime` in the tooltip.
- Tiles for several items: `.collage`. The first picture is large, and what does not fit is "+20".
- Pictures: reserve the box with `aspect-ratio` before the picture is there. An item without a picture gets a tile with its icon, not a brand picture.

## Forms

- `.form-grid`: the label stands above its field, help below it (`.field-hint`, linked with `aria-describedby`).
- `.setting-rows`: one line for each setting, with what it is and does on the left and its control on the right. Changes are saved at once.
- An error stands at the field, says what to do, and sets `aria-invalid`. What was typed stays.
- `Modal` asks before it throws away typed text.
- Check on submit first, and then again while the person corrects it.

## Icons

`ui/components/Icons.tsx`: a 20 px grid, a 1.6 px line, `currentColor`. Draw new ones the same way, with `icon("path data")`. One icon has one meaning in the whole app. No emoji as icons.

## Markup for other frameworks

The CSS needs the class names, the `data-` attributes and the ARIA attributes (`aria-pressed`, `aria-selected`, `aria-current`, `aria-expanded`), because styles hang on them. The component files are small and are the reference. These pieces have logic that is worth porting with care: `interaction.tsx` (focus, dialogs, keys), `contextMenu.tsx`, `Tooltips.tsx`, `LongList.tsx`, `SuggestField.tsx`, and for rules `ruleModel.ts` and `ruleDrag.tsx`.
