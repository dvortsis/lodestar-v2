# X-va-page-frame-a: one screen for what isn't here, and for a server that can't be reached

Package VP-3 of the visual audit (2026-12-22), part 1 of 3: VA-034, VA-096 and VA-120. The runner approved the plan on 2026-12-25.

## What isn't here (VA-096, VA-120)
There were four looks for it. Now there is one, the illustrated state screen.
- **A mistyped address says "Page not found"**, also under Insights and Settings. Those two said "not available in this build", which was wrong: every stage and screen is built in. A Settings screen whose settings the server doesn't have still says so.
- **A deleted alert and a torrent that isn't in the index** use the same screen with their own words, in place of the page. The search drawer keeps its own short form.
- **One step back:** to Help, Discover, Alerts, Insights (with its range) or Settings, by the address, or else to Search. The address itself is never shown.
- **It's in the middle of the window:** on a phone the text is centred under the picture; from 1024 px the text and the picture stay side by side (§10.19), with as much room on their left as on their right. Without a picture the text is in the middle.

## A server that can't be reached (VA-034)
- **An illustration that can't load leaves no frame** and no empty room, on every screen that has one.
- **The page says it once.** The "Lost contact" banner is hidden, from screen readers too, only while the page under it says "Can't reach Lodestar" itself. On a page that was already open, the banner stays.

- **A screen reader hears it.** The page comes without a navigation, so its title and text are an alert. A page that isn't found says so in its title as the navigation ends; before, only "Lodestar" was read out.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)
Search's first view grows by 14 B, within its limit. The two "gone" pages load only when needed and have their own entries. Each limit leaves up to 11 B of room.

| Budget | Limit before | Measured | Limit now |
|---|---|---|---|
| `/t/[hash]` route | 16,192 B | 16,336 B | 16,344 B |
| Search index-state banners, on demand | 5,449 B | 5,505 B | 5,512 B |
| Insights overview | 51,712 B | 51,762 B | 51,770 B |
| Detail drawer | 29,027 B | 29,040 B | 29,048 B |
| Settings Jobs, first view | 28,608 B | 28,610 B | 28,620 B |
| Alert that is gone, on demand | new | 4,005 B | 4,016 B |
| Torrent that is gone, on demand | new | 3,053 B | 3,064 B |
