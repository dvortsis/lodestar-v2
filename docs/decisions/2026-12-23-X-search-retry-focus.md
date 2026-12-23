# X-search-retry-focus decisions

- **When Search's results load by themselves, focus that was on Retry goes to the results.** After a failed load the page tries again on the first interaction, and reaching Retry with the keyboard is one. The load then removed the alert with the focused button in it, and focus fell to the page body. It now goes where a pressed Retry sends it: the list's active row, or the results region.
- **Only after a failed load:** if something had focus just before the results render and nothing has it after, the results get it. Focus that is still somewhere, such as the search bar, stays there, and a first load that works never moves it.
- **No size limit is raised.** Search's first load is 45,054 B of 45,056 B (45,052 B on `main`). The success branch no longer clears the retry marker, because a load that worked never runs again.
- **The tests fail a stylesheet, not a script.** Vite doesn't ask for a failed stylesheet again, so the second try succeeds without it in every browser, while some browsers keep a failed script for the page's lifetime.
