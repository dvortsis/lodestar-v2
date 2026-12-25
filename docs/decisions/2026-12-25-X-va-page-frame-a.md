# X-va-page-frame-a: one screen for what isn't here, and for a server that can't be reached

Package VP-3 of the visual audit (2026-12-22), part 1 of 3: VA-034, VA-096 and VA-120. The runner approved the plan on 2026-12-25.

## What isn't here (VA-096, VA-120)

There were four looks for it. Now there is one, the illustrated state screen.

- **A mistyped address says "Page not found"**, also under Insights and Settings. Those two said "not available in this build", which was wrong: every stage and screen is built in. A Settings screen whose settings the server doesn't have still says so.
- **A deleted alert and a torrent that isn't in the index** use the same screen with their own words, in place of the page. The search drawer keeps its own short form.
- **One step back:** to Help, Discover, Alerts, Insights (with its range, and nothing else of the address) or Settings, by the address, or else to Search. The address itself is never shown.
- **It's in the middle of the window:** on a phone the text is centred under the picture; from 1024 px the text and the picture stay side by side (§10.19), with as much room on their left as on their right. Without a picture the text is in the middle.

## A server that can't be reached (VA-034)

- **An illustration that can't load leaves no frame,** on every screen that has one. On this state screen it leaves no empty room either: the text moves to the middle. The empty states of Search, Alerts, Compare, Discover and Insights keep their text at the left from 1024 px.
- **The page says it once.** The "Lost contact" banner is hidden, from screen readers too, only while the page under it says "Can't reach Lodestar" itself. On a page that was already open, the banner stays.
- **A screen reader hears it.** This screen comes some time after the navigation, when the server hasn't answered, so its title and text are an alert. A slow answer can make a screen reader say the title twice: better than not at all.

## Titles

A page that isn't found says so in the tab's title as the navigation ends, so a screen reader hears it; before, it heard only "Lodestar". A deleted alert and a missing torrent, known only after the navigation, are alerts. Each gives the earlier title back when the reader leaves, because several pages set none of their own.

## Size (granted by the runner, `docs/owner-decisions.md` §2.26)

Search's first view is 12 B smaller. The two "gone" pages load only when needed and have their own entries.

| Budget                                | Limit before | Measured | Limit now |
| ------------------------------------- | ------------ | -------- | --------- |
| `/t/[hash]` route                     | 16,192 B     | 16,336 B | 16,344 B  |
| Alert route                           | 37,582 B     | 37,653 B | 37,660 B  |
| Search index-state banners, on demand | 5,449 B      | 5,574 B  | 5,580 B   |
| Insights overview                     | 51,712 B     | 51,762 B | 51,770 B  |
| Search results                        | 48,476 B     | 48,485 B | 48,488 B  |
| Detail drawer                         | 29,027 B     | 29,040 B | 29,048 B  |
| Alert that is gone, on demand         | new          | 3,455 B  | 3,466 B   |
| Torrent that is gone, on demand       | new          | 3,289 B  | 3,296 B   |

**12 Settings screens' first views** grow by about 65 B each, with limits of measured + 12 B. It's one shared part counted twelve times: the framework's `error` helper, which the Settings route needs to answer an unknown screen as not found. A reader loads it once. Loading it only then measured larger (+168 B).
