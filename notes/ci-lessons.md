# What red checks taught us
The runner's running list: one line per cause, newest first, with the rule that prevents a repeat. A cause that comes back a second time gets a fix in the tests or the workflow, not another re-run.

## 2026-12-25T06:00Z to 2026-12-26T05:45Z
57 runs ended red. 42 of them tested nothing: 30 belong to the bot's own commits of redrawn pictures (no job runs on them), 12 are the summary check that stays red while pictures are being redrawn. The other 15, by cause:

| Cause | Red runs | What prevents it |
|---|---|---|
| A test that depended on timing or on a count without room (Tab presses, a scroll, a table filling, a busy Windows machine) | about 7 | Wait for the state, not for a time; a loop guard gets half as much room again as the page needs; repeat a new test many times before it goes into a required job |
| A page over its size limit by a few bytes, because `main` had moved | 2, and a third today | Limits get 100 B of room over the size measured in CI, not 12 (X-ci-steady) |
| Pictures or rules that the change itself altered | about 3 | Run the whole Playwright `core` project before the pull request |
| A fault in the app that a test found | about 3 | Nothing to prevent: that's what the tests are for. Look for the same fault elsewhere (the parts that couldn't load were in about 60 places) |

Beside these, two runs stalled for five minutes while fetching the code, and tested nothing: a short limit and a second try (X-ci-steady).

## Open causes
- **The printed Insights page took two Letter pages once** (1024 px). It had 8 to 16 px to spare, less than a line; without its web font it always takes two. A fault for people too. Fix: room for two to three lines (X-flake-insights-print). Rule: a layout or a limit that must fit gets room for one more line, and its test tries that line.
- **A stalled checkout:** three times between 2026-12-25T23:47Z and 2026-12-26T05:45Z. X-ci-steady.
