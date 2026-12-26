# X-discover-restart-note: Discover says where the reader is that the list started over

When a page can't be fetched because the list has changed (its cursor expired), Discover starts the list again from the top and says so above it. The reader was at the list's end and never saw it. This was the follow-up in `2026-12-23-X-va-results-list.md`.

- **The words and the look stay:** the same quiet line as on Search, in the same place, in English and Chinese.
- **The reader is brought to it,** and keyboard focus goes to row 1, as on Search. If the focus is outside the list, it stays there.
- **It comes with the new rows,** in one step. It used to come before them and move the old rows down.
- **It goes with the next page, once it's out of sight,** or with a new tab. Its going moves nothing on screen: the list keeps the reader's place. In a window so tall that the line is still in sight when the next page comes, it stays.
- **A list that can't start over** says so there too, with the focus on Retry, and asks once. From 1024 px it used to ask again at once, about 55 times a second, for as long as the server failed.
- **A list that comes back empty,** or that the server hides, gives the focus to its heading.
- **It's announced once, politely,** by the region that already announces a tab's count. Nothing is said on a first visit.
- **The next page waits until the reader is at the top.** From 1024 px, where pages load by themselves, the list asked for page 2 right after starting over, as if the reader were still at its end.

Size (runner, §2.26): the Discover route goes from 37,129 to 37,355 B (+226 B), limit 37,367 B. The total first load doesn't change.
