# X-search-box-large-text: Search's box grows with the text

X-va-large-text found that Search's box cut off the bottom of its text at 200%, as its height was fixed at 48 px.

- **The box is one line of its text and its padding high:** `calc(1lh + var(--spacing) * 6)`. That is 48 px at the usual size, as before, and 72 px at 200%. `lh` is the line height in use on the box itself, so it also follows a reader's own style sheet, which a size in a token wouldn't.
- **The box painted before the app starts has the same height** (`app.html`), so nothing jumps when the app takes over.
- **The suggestions hang from the same measure,** 9 px under the box at every text size.
- **`--query-bar-height` stays 48 px.** The table view uses it only to leave room above itself.
- **The large-text test's exception for the box is gone.**
