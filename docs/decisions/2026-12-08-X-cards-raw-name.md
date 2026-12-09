# X-cards-raw-name decisions

Slice `X-cards-raw-name`, the card half of I15 that `2026-11-22-X-search-toolbar.md` ("Raw name only") deferred because the Search cards chunk was 97 B over its limit. List and Table already show the raw name only when it differs from the title; cards now match them.

- **The rule is the List's.** A tile shows the torrent's raw name under its title only when the hit has a title and it differs from the name (`hit.title !== null && hit.title !== hit.name`, the same test as `ResultRow.svelte` and the table's `rawName`). Bidirectional controls show as markers, as everywhere else (§20).
- **The look is the List's.** One line in the mono face, small text, muted, cut with an ellipsis, using the List's own `rr-raw` / `rr-raw-name` classes from `results/row.css` (loaded with the results chunk, before any card), so the chunk adds no CSS. The tile shows the raw name alone, as the Table does, without the List's "resolved via" note: the drawer has both. The tile keeps its height (four comfortable rows): the extra 18 px line fits beside the two-line title, the badges, three lines of facts and the 44 px coarse-pointer actions. The cards e2e spec checks at 390, 760 and 1600 px that the actions still end inside the tile and that neither the title nor the raw name is clipped (both hide overflow, so the bounding box alone can't catch a squeeze).
- **The row actions load with the card list, not after it (size).** `CardList.svelte` imported `RowActions.svelte` dynamically; Vite then wrote that chunk's whole preload list into the cards chunk. A static import drops it. The actions chunk is the one the results panel already fetches with the first results, so nothing extra is downloaded, and the actions now render with the tiles instead of appearing a moment later. The static import moves one module in the results chunk's order, which grows that chunk by 1 B; the builder raised its limit by that byte (§2.26, granting this slice `web/.size-limit.mjs`) rather than keep an import whose only job was the bundler's ordering.
- **Size (`npm run size:ci`, gzip; one limit change: Search results (lazy) 45,221 → 45,222 B).**

  | Entry                     | main     | raw name only       | this branch | limit    |
  | ------------------------- | -------- | ------------------- | ----------- | -------- |
  | Search route JS (initial) | 45.05 kB | 45.05 kB            | 45.05 kB    | 45.06 kB |
  | Search results (lazy)     | 45,221 B | 45,221 B            | 45,222 B    | 45,222 B |
  | Search cards (lazy)       | 8,939 B  | 9,055 B (95 B over) | 8.35 kB     | 8,960 B  |

  Every other entry measures the same as on `main`.
