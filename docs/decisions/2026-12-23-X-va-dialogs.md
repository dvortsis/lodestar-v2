# X-va-dialogs decisions

Visual audit VA-025, VA-030, VA-079 and VA-091. The runner approved the plan on 2026-12-23. The changes are in the shared modal (`web/src/lib/ui/overlays`), so every dialog and sheet gets them.

- **The page behind a modal is dark in dark mode** (VA-030). The backdrop was the text colour at 40%, which is light in a dark theme. The new token `--color-backdrop` (`docs/design-tokens.md` §2, a refinement of §10.18 the runner granted) is black at 50% there. Light mode looks as before. No theme file and no palette changes.
  - It goes by the mode set on the page element, so custom themes follow it. `light-dark()` doesn't work here: the build turns it into variables that only a stylesheet's own `color-scheme` sets, so every theme but Riverstone would get the light value.
- **A dialog over a sheet dims the sheet too.** Its backdrop was on a layer below the first panel (Workers' drawer and its questions). Both are on one layer now, and the later one is on top.
- **Every footer button is on screen** (VA-025). A footer wraps when its buttons don't fit one row. Below 480 px, three or more stack at full width, and that dialog scrolls as a whole, so a short window (the on-screen keyboard) can still reach them. A long label wraps inside its button.
- **The keyboard reaches all of a dialog's text.** When the text scrolls inside the dialog, it's a Tab stop with a focus ring and the dialog's title as its name, so the arrow keys, Home and End scroll it. Before, text with no control beside it was out of reach in a short window, on a wide one too. A dialog whose text fits has no extra stop, and focus on opening stays where it was.
- **Cancel is on top of the stack and the main action at the bottom** (runner). The order on screen, for Tab and for a screen reader is then the same (WCAG 2.4.3), and the same as on a wide window. Focus starts where it did: on Cancel, except on Save in the question about leaving with unsaved changes, and on Sign in in the one after a session ended. The audit had asked for Cancel last.
- **Toasts are a layer above modals,** so a failure can be read and closed while a dialog is open. While a dialog or a bottom sheet is open they show at the top of the window, off its buttons.
- **Dialogs keep 16 px at each side** on a phone (VA-079).
- **One rule for footers** (VA-079): Cancel first and outlined, other choices next, one filled main action last. Red is for what deletes, revokes, can't be undone, or lets held torrents through (runner, for Workers' release). The two 18+ dialogs, Filters' change dialog and the question about logging searches now follow it.
  - Leaving a screen with unsaved changes keeps "Discard" outlined, because Save is its filled action (runner).
- **The command palette keeps its top edge** at 15% of the window while its list changes (VA-091): `placement="top"` on `Dialog`.
- **Seven size limits go up to their measured size** (runner). Each is a part loaded on demand that carries a dialog; no first view's limit changes:

  | Limit | Was | Now | This change adds |
  |---|---|---|---|
  | Settings companions parts | 35,500 B | 35,732 B | 266 B |
  | Filters dialogs | 36,040 B | 36,272 B | 262 B |
  | Workers drawer and dialogs | 45,460 B | 45,712 B | 266 B |
  | Sources companion chip and setup | 31,480 B | 31,543 B | 266 B |
  | Detail drawer | 28,880 B | 29,003 B | 123 B |
  | Settings connection screens | 18,670 B | 18,672 B | 11 B |
  | Detail sections | 51,370 B | 51,493 B | 123 B |
