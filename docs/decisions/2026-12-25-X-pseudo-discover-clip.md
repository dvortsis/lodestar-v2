# X-pseudo-discover-clip decisions

Only the nightly longer-words check changes (`web/e2e/ui-checks/pseudo-locale.pseudo.test.ts`), not the page.

- **What failed:** "discover: fits, is not clipped", on a phone and on desktop, in the nightly run on `main` at 84d7e930: the panel of the newest torrents was 4 px shorter than its content.
- **Nothing stays cut off.** On the first load Discover's rows rise 4 px into place, one after the other, for under half a second. The last row sticks out of the panel until it arrives, and the panel hides what sticks out. Once the animations have ended, content and panel are the same height.
- **Since #1664:** the rows had a scroll box of their own before, and lie in the panel now. The check passed 6 of 6 times on the commit before it and failed 6 of 6 on its merge.
- **The check waits until every animation that ends has ended** (10 s), then reads the page. One that repeats for ever isn't waited for. It still fails when the panel is really too short: tried with a fixed height.
- **The rise itself stays:** it's the reveal of §10.2, and readers who ask for reduced motion don't get it.
