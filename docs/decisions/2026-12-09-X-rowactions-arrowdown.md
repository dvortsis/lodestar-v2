# X-rowactions-arrowdown decisions

Runner brief, 2026-12-09Z, from runner records r14 (`docs/decisions/2026-11-23-runner-records-r14.md`): a search row's More button now opens from ArrowDown before the menu's chunk has loaded, as the detail drawer's More actions button does since #1081. Architecture §10.4 (row actions), §10.13.

## What changed
- **ArrowDown on the More placeholder opens the menu** once its chunk has loaded, with focus on the first item. Before, the placeholder (shown until the first press loads Bits UI) only answered clicks, so ArrowDown did nothing. Enter and Space already worked: they click the button with no pointer, which opened the menu on its first item.
- **ArrowDown only, not ArrowUp** (refinement of #1081's pattern, runner's call per `docs/owner-decisions.md` §2.19). The detail placeholder also takes ArrowUp, but the loaded trigger (Bits UI's) answers ArrowDown, Enter and Space only. Matching the loaded trigger keeps the key behaving the same before and after the chunk arrives.
- **The placeholder's ArrowDown stays out of the list's keys.** In Cards the list treats ArrowDown from a control inside a tile as a move to the next row of tiles, which would move focus away and close the menu ArrowDown had just opened. The Results list ignores keys from controls, so it is unaffected.
- **Size:** Search results (lazy) measures 45,268 B against its 45,222 B limit (+46 B; `main` measures 45,222 B). Held for the runner: no raise without its call.
