# X-va-settings decisions

Package VP-6 of the visual audit of 2026-12-22, in two pull requests. This one: the Settings navigation (VA-024), "Find a setting" (VA-029) and touch targets (VA-032). The runner approved the plan on 2026-12-25.

- **The list of screens scrolls in its own box** from 1024 px. The navigation fits in the window under what is above it (the top bar, a banner), so its last screen can be reached without scrolling the page. The search box stays above the list. The current screen's item comes into view by that box's scroll alone: the page and the focus don't move.
- **Search finds the parts of the hand-built screens** (§10.10.3 asks for this registry): 39 parts in `settings/shell/find-parts.ts`, each with other words people use, such as "malware" for Packs. Language & region's fields and the watch folder's come from the schema, with their values.
  - **Going to one:** the page scrolls to it, its section is outlined as a field is, and its heading takes the focus, so a screen reader says where it is. A part with no heading gives the focus to its first control.
  - **The page that opens does it,** not the search: a direct link, Back and Forward go there too, and unsaved changes are asked about first. A field that is opened this way is outlined as well.
  - **It stays there while the page loads,** for up to 20 s, because Security and Logging load blocks above their parts. It looks again only when the page changes: measuring on every frame kept an idle page's main thread 12% busy, on a processor slowed 6 times. Any key, click, scroll or input ends it, so it never takes the page from someone who has moved on.
  - **The labels are copies** of the screens' own. Sharing them would have added 120 to 280 B to every hand-built screen's first view. A test fails when a copy differs.
  - **A new section can't be forgotten:** a test reads those screens' source and fails for a section heading that is neither listed nor left out with a reason. It can't see a section with no id.
  - **Companions** has its screen entry only for now (runner): another slice is changing it.
- **When nothing matches, a link goes to Help.** §10.10.3 wants a search of the help pages, which Help doesn't have.
- **Touch targets:** "Back to Settings" and the links that stand alone on the Overview, Logging, Updates, About and Add torrent files are at least 44 px. Links inside a sentence stay as they are.
- **The search box has the fields' own border** (VA-039), as every other field.
- **Sizes** (runner, §2.26): "Settings find" 6,241 → 9,919 B, loaded only when someone searches. It holds both languages, as every chunk with messages does. Each Settings first view grows by about 232 B, most of it the scrolling list.
