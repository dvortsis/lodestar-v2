# Principles

When two of these compete, the higher one wins.

1. **Content first.** The frame is quiet and the content gets the space. Controls that are rarely used wait behind one click. Pictures of the brand never stand among results.
2. **Show only what is true.** Each number, bar and state comes from something the app measured. When the total is unknown, show no percent. An estimate gets a "~".
3. **Status only when it is news.** Everything being fine needs no badge. "Completed" is plain text. A colored badge means that someone should look.
4. **Undo beats asking.** Do it at once and offer Undo for 8 seconds. Ask only before something is lost for good.
5. **Nothing jumps.** Reserve the place of what is still loading. Keep the scroll position, the selection and the item under the pointer when the page changes.
6. **Answer within 100 ms.** Each click changes something at once, even when the work takes longer.
7. **One way to do it, several ways to reach it.** The button in the row, the right-click menu and the command palette run the same code, ask the same question and are switched off for the same reason.
8. **Same place, same look, same word** for the same thing on every page and in every skin.
9. **A skin changes the clothes, not the body.** Order, labels, sizes of targets and behavior are equal in all skins.
10. **Dense but calm.** Line up numbers and columns, separate with space and thin lines, and use color for meaning. Don't put a card around everything: lists are rows with lines between them.

## One main action

Each area has at most one filled button (`.primary-btn`). Everything else is outlined, quiet or a link. A destructive button is outlined until it is the answer to a question; only then it is filled.

## What to avoid

- Cards in cards, a row of equal cards for everything, or a dashboard of numbers that nobody uses.
- A badge, icon or color on each row that says the same everywhere.
- Text that explains what the control already says.
- Blur (`backdrop-filter`) on repeated elements or behind dialogs. It cost up to 100 ms for each click.
- Motion without a reason. Only running work moves.
- A toast for a result that the page shows anyway.
