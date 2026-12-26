# X-row-actions-room decisions

Search's row actions (Copy magnet and More) load just after the first rows. The row made room for them only then, so its text lost 57 px, and on a 320 px screen with large text the discovered date dropped out.

- **The row holds two hidden boxes with the actions' own sizes until they load** (§10.4), the word "Copy magnet" included. So their room is right at every width, text size, language and pointer, without a number to keep in step.
- **If the actions can't load, their room stays empty.** The drawer has them too.
- **Only Search's List has this.** Cards load their actions with the tiles; Discover, Alerts and an open group's versions have none and keep no room.
- **Compact hides the label in `row.css`,** not in the component. That saves more than the boxes cost, so no size limit changes.
