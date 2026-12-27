# Behavior

## Keyboard

| Key | Does | From |
| --- | --- | --- |
| Ctrl+K | Command palette: pages, commands, skins, search | Frame |
| `/` | Focus on the search | Frame |
| Alt+1 to 9 | Go to a section | Frame |
| `[` | Collapse or open the rail | Frame |
| `r`, `i`, `t` | Refresh, details panel, menu bar | Frame |
| `?` | All keys of this page | Frame |
| j, k, arrows, Home, End | Move in a list | Page |
| Enter or Space | Open the item | Page |
| x, Ctrl+A | Select or deselect one, select all | Page |
| Ctrl+Z, Ctrl+Y | Undo, redo in the rule builder | Builder |
| Esc | Closes only the layer on top | Both |

- Single keys do nothing while someone types, and can be switched off. Use `ignoreKey` and `useSingleKeyShortcuts` for your own.
- On a Mac, Cmd+K opens the commands too. `ignoreKey` skips every other key with Cmd, so add Cmd yourself where your own shortcut uses Ctrl.
- A list is one stop for the Tab key (`tabIndex` 0 on the active row, -1 on the others). Arrows move inside.
- A docked details panel is part of the page, so Esc leaves it open. When it covers the page, Esc closes it.

## Mouse and touch

- A click shows an item in the details panel. A double click opens it. Shift+click selects a range, Ctrl+click adds one.
- A double click on a button that opens something counts as one click (`useSingleOpening`, built in).
- Each hover action is also in the row's menu, and always visible for touch and for the focus.
- A click beside a dialog closes it, unless something was typed.

## Right-click menus

- Every row, card and page has one: `openMenu(event, entries, label)`. The button "More actions" opens the same menu with `openMenuBelow`.
- `rowEntries` builds the entries from the buttons of the row, so they never disagree.
- Order: open, main actions, a line, select and copy, a line, clear, delete.
- An entry that can't be used now is off and says why (`disabled` and `why`). An entry that makes no sense here is left out.
- Text fields and links get their own entries, because the browser's menu is replaced.

## Tooltips

- Write them as a `title`: `title={tip("Heading", ["Label", value], "A sentence.")}`. The kit draws them in the style of the skin, for the pointer and for the focus.
- A tooltip adds something: the full name, the exact number, the shortcut. It never repeats the label, and nothing important stands only there.
- A control that is off says why: `disabled {...off(!name && "Enter a name first")}`.

## Actions

| Kind | Example | Do |
| --- | --- | --- |
| Can be reversed by the same control | Pause, a switch | At once, no message |
| Can be undone | Hide, clear from a list | At once, and Undo for 8 seconds |
| Can be undone, but stops work | Clear a task that still runs | A question that says what is stopped, and that no file is deleted. Then Undo |
| Costs time or space, but loses nothing | Copy 640 items | One question with the number and the size, in place of the buttons |
| Lost for good | Delete files | `ConfirmButton` in a row, `ask` from a menu: the question names what, how many and how large. The button says "Delete 3 files", not "OK" |

The control shows at once that it was pressed, and can't be pressed twice while it works.

## Clearing and deleting many

`sample/Tasks.tsx` shows all of this. A list of work or history offers both, side by side and never as one: **Clear from list** takes entries away and keeps the files, **Delete…** erases the files too.

- For everything: a menu "Clear or delete all" at the top of the page. It offers what has ended, everything, and after a line the deleting.
- For some: a check box on each row, one for all above the list, and Shift+click for a range. The actions take the place of the filters, so the list does not move. "Deselect all" leaves the selection.
- For one: in the menu of its row. For a section that has ended: a button in its heading.
- Only what is listed is selected. A filter that hides a row takes it out of the count.

## Moving parts by hand

For the rule builder and anything else that is put together from parts (`useRuleDrag`):

- A press becomes a drag after 5 px, so a click stays a click. With the mouse a part can be taken anywhere, with a finger only at its handle, because a finger scrolls.
- Nothing moves until the part is let go. The part turns pale, its name follows the pointer, and a line shows where it will land. Close to the edge of a group, the place beside the group is meant. The page scrolls when the pointer is near its top or bottom.
- Esc puts everything back.
- Everything also works without dragging: arrow up and down on the handle move a part, into and out of groups too. Delete removes it. The "…" menu has the same and more, and a click on a part at the side adds it at the end.
- Each change can be undone (Ctrl+Z, Ctrl+Y, and two buttons). Typing one word is one step. The focus stays with the part that was changed.

## Loading

| After | Show |
| --- | --- |
| 0 ms | The control reacts. The old rows stay, a little paler |
| 150 ms | Skeletons, if there are no rows yet |
| 300 ms | The old rows go, because they would look like the answer to the new question |
| 3 s | `Working` says what is being read and for how long |

- A refresh keeps the rows and only draws a line at the top edge.
- When reading again fails, keep the old rows and say so above them, with "Try again" (`ReadStatus` with `stale`).
- New rows never push the list down while someone reads. Offer a button "12 new" at the top (`.new-rows`).
- An answer that comes late to an old question is thrown away. Cancel the request when a new one starts.

## Progress

- Only running work moves. Paused, stalled, failed and waiting stand still, and can be told apart without color.
- When something has a whole and a present run, show both, with names: "Source 65%" and "This sync 36%". Never one bar that jumps back.
- No percent while the total is unknown.
- A finished bar says "All" or goes away.
- A speed is evened out over some seconds, has three digits, and is zero at once when the work stops. The scale of its line changes in steps, so that a steady speed looks steady.
- Work that goes on while the page is used has a row above the bottom bar, with Cancel.

## Dialogs and focus

- Work that is not saved is not lost on the way: a rule stays open while another page is shown, and after Cancel the message offers "Go back to it".
- `Modal` uses `<dialog>`: the focus goes in, stays inside, and returns to the button that opened it. If that button is gone, it goes to the nearest thing that makes sense.
- One dialog at a time. A question inside a dialog takes the place of its buttons.
- After removing a row the focus goes to the next row, not to the top of the page.

## Messages

Pass the last result to `status`. It is read to screen readers, stands in the bottom bar, and is kept in the list behind the bell. Use the toast only for Undo. Problems that go on stand where they belong, and at the top of the page (`notice`) when they concern the whole app.

## What is remembered

For the next visit: skin, palette, density, text size, rail, width of the panel, view, size of pictures, collapsed menu bar. For this visit: scroll position of each list. In the address: page, search, filters, so that Back and a link work. The sample only does this for the page.

## Motion

120 to 200 ms, ease-out, and only `opacity` and `transform`. Nothing slides in when a page opens. With reduced motion everything stands still, and the information stays.
