# X-dr-small-a decisions

Nine small findings of the 1.0 design review, in Search, the Builder and the torrent's details (runner: all of them go into 1.0).

- **A hovered row's buttons cover no text** (runner). Beside the drawer and in a narrow window they are icons, and the title and the raw name keep their room free, so nothing is covered and nothing moves on hover. This replaces DR-a-10's "the hidden actions hold no space": the title gives up the width of two icons (64 px, 80 px beside the drawer) for it. The facts' line keeps its whole width beside the drawer (VA-108). In Compact at 320 px with a mouse a grouped row then shows no age; the details have it.
- **Every card fills its row** (part of VA-008, planned for 1.1), so the gaps are even, and the buttons stand at the card's end. Its height and its facts don't change.
- **A pattern is named in its filter chip:** "Pattern: /…/". The API's schema had left out the clause the server sends for one (`regex`), so the interface fell back to "Filter". The schema has it now; what the server sends is unchanged.
- **The Filters button is as tall as the controls beside it.** At 360 px the toolbar is 14 px wider for it, so the width under which the hidden count stays out moves with it (14.5 → 15.5rem), and nothing else changes there.
- **Forced colours draw the bars as outlines** (`forced-colors:border`), in the system's colour: they are backgrounds, which forced colours remove. The Insights bar lists that share the chart get it too.
- **Two leftovers of X-update-outcomes** (runner). While an installed update waits for Windows to restart, the line under the version on offer says "Restart Windows first, to finish the update that's already installed.", because a newer version can be on offer by then. A test covers a `told.json` that names another answer.
