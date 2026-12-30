# What red checks taught us
The runner's running list: one line per cause, newest first, with the rule that prevents a repeat. A cause that comes back a second time gets a fix in the tests or the workflow, not another re-run.

## 2026-12-27T12:40Z to 2026-12-30T12:40Z
- **A Windows update test in the nightly found a failure told twice.** The test pretends a restart by opening a second copy of a part in the same process; the first copy's background task lived on, and on a busy machine it told the same thing as the second. The app is right: a real restart ends the process. Fixed by X-flake-rollback-restart (#1873), in the helper all these tests use; the Unix update tests don't have the fault. Rule: a test that pretends a restart ends everything the old copy started, its background tasks included, before it opens the new one.
- **A Windows test found a few bytes in the write-ahead log after a clean stop,** in the pull request of the repair above. The test stops right after a start, and the start's background sweep of the pair records wrote its mark after the stop's last checkpoint. The app is right: such a late write is accepted and read at the next open. Same slice, same kind of fault as the one above, so it's the second time. Rule: a test that starts the pipeline and then looks at what a stop left first makes sure that the start's background work is done or not due.

## 2026-12-27T09:45Z to 2026-12-27T12:40Z
- **Two new tests of the Prowlarr source failed in the macOS nightly.** They wait for Lodestar to send a key to a program on 127.0.0.1. macOS doesn't say which program is listening, so Lodestar refuses there, as it's meant to. Pull requests don't run macOS, so nothing showed it before the merge. Fixed by X-macos-local-login-tests: they run on Linux, as the companions' tests already do. Rule: a test in which Lodestar sends a login to a program on this computer names the platforms it can run on, and a new one looks at how its neighbours split them.

## 2026-12-27T07:40Z to 2026-12-27T09:45Z
- No red run. **`tools/red_runs.py` read only the CI, Web and E2E workflows,** so the red update smoke below wasn't in its list. It reads the package, companions, gates, fuzz and nightly workflows too now. Two days read again with it: nothing new but one Windows package job whose machine was lost before its log was kept; the next push's was green.

## 2026-12-27T03:40Z to 2026-12-27T07:40Z
- **The update smoke still expected what a rollback used to do** (a setting changed after an update went back). The change was meant, and the check was right to say so; the session's own tests don't run the smokes in `packaging/smoke/`. Rule: a change to what an update, a rollback or a first start does searches `packaging/smoke/` and `docs/operations/` for the old expectation before the push.

## 2026-12-27T02:00Z to 2026-12-27T03:40Z
- **A file that wasn't formatted got pushed, because the session's own filter hid the warning.** The approved sentence was shorter, so the formatter wanted one line instead of three; the session searched the check's output for errors only. Rule: judge a check by its exit code, and read its output unfiltered when the code isn't 0.
- **A new first page met three browser tests that build a server of their own** (`web/e2e/session.fixture.test.ts`). The shared fixture had been given the answer to the new question; these three hadn't, so they landed on the question. Rule: a change that puts a page in front of others searches the tests for every place that answers for the server itself, not only the shared fixture.

## 2026-12-26T18:40Z to 2026-12-27T02:00Z
- **One of about 4,800 crash-simulation cases failed in the first weekly long run** (switching workers off). The test took the store as final once nothing had changed for 200 ms; a disk that stalls between two of the writer's steps breaks that. The same case then passed 656 times in a row, and only stalling single writes on purpose brought the failure back (29 of 300; none of 252 with the repair). No switched-off worker got anything in any of them. Repair and record: X-gates-keep-cause. Rules: "nothing changed for a while" isn't "finished": wait for a mark that the writer sets last. A check that hides its output keeps it encrypted, so a rare failure can be explained the first time.

## 2026-12-26T05:45Z to 2026-12-26T18:40Z
- **A browser test measured a page before a part of it had loaded** ("the drawer stays one column"). The same kind as "a test that depended on timing" above, so the whole suite was searched: every test that measures the page ran twice with the separately loaded parts held back, and twelve more acted too early. All thirteen are fixed (X-guide-shots-refresh). Rule: a test that measures, presses a key or saves waits first for every part it measures or that answers. Holding parts back finds such tests without waiting for a slow machine. One case was a fault in the app: a result row made room for its buttons only once they had loaded (X-row-actions-room).
- **A 24-hour run on testerbox stopped after 10 seconds** (not CI). Its watch took Lodestar's own start for a restart, and the dry run hadn't shown it, because it tried a stand-in for the watch. Fixed (X-cr-qual-watch-start). Rules: a dry run goes the run's own way through the code; a watch counts events from the exact moment it began; a stop writes down what it saw.

## 2026-12-25T06:00Z to 2026-12-26T05:45Z
57 runs ended red. 42 of them tested nothing: 30 belong to the bot's own commits of redrawn pictures (no job runs on them), 12 are the summary check that stays red while pictures are being redrawn. The other 15, by cause:

| Cause | Red runs | What prevents it |
|---|---|---|
| A test that depended on timing or on a count without room (Tab presses, a scroll, a table filling, a busy Windows machine) | about 7 | Wait for the state, not for a time; a loop guard gets half as much room again as the page needs; repeat a new test many times before it goes into a required job |
| A page over its size limit by a few bytes, because `main` had moved | 2, and a third today | Limits get 100 B of room over the size measured in CI, not 12 (X-ci-steady) |
| Pictures or rules that the change itself altered | about 3 | Run the whole Playwright `core` project before the pull request |
| A fault in the app that a test found | about 3 | Nothing to prevent: that's what the tests are for. Look for the same fault elsewhere (the parts that couldn't load were in about 60 places) |

Beside these, two runs stalled for five minutes while fetching the code, and tested nothing: a short limit and a second try (X-ci-steady).

- **The printed Insights page took two Letter pages once** (1024 px). Fixed (X-flake-insights-print). It was a real fault: with a browser's own margins it always took two, but the test printed without margins and had less than a line to spare. Rules: a test sets things up the way people have them; a layout or a limit that must fit gets room for one more line, and its test tries that line. Why CI printed without the web font once isn't known.
- **Tests that check that something is absent before the part that would show it has loaded** (review, not a red run; three files). They pass whatever the code does. Rule: wait for the part first, then look; undo the condition once and see the test go red.
- **A browser test's route handler was still reading a response when the test ended** ("Response has been disposed"; the page itself was fine). Second time, in another file: so the clean-up moves into the fixture every test shares (X-ci-steady). Rule: a test that fails one part names that one part (`web/e2e/support/chunk.ts`), it doesn't fetch and read them all. Fixed in #1812; three more red runs before the merge had the same cause, none since.
- **The pseudo-language check ran only at night, and found something twice** (2026-12-24 and 2026-12-26): a page changed in a pull request, and `main` was red the next morning. Two correct words (a source's name, the browser's own "and" in a list) were taken for untranslated English; until 2026-12-25 the check had opened a page that doesn't exist, so nobody saw them. Merged with X-ci-steady: the check runs on pull requests that touch `web/`. Rules: a check that takes under two minutes runs before the merge; a check fails when the page it should look at isn't there.
- **Pull requests without any CI for 47 minutes** (2026-12-26): GitHub saw a conflict that git in the session didn't, after a branch they were stacked on had merged, and it starts no CI on a conflict. Rule: after each push, ask GitHub whether the pull request is mergeable (`gh api repos/dvortsis/lodestar-v2/pulls/N --jq .mergeable`).
- **A check that something doesn't happen could pass without anything having been tried** (review, not a red run). Rule: such a check also shows, in the same run, that the attempt was made and would have been seen.
- **A merge of `main` without a conflict didn't build, twice in one day** (2026-12-27): a Rust test called a function whose arguments had changed, and a typed browser-test row lacked a new field, so three browser jobs failed on the same line. Rule (steward skill): right after a merge, `cargo check --workspace --all-targets`, `npm run check` and `npm run e2e:typecheck`, before any long test.
- **The unsafe-code policy check refused a document** (2026-12-28): a command in CLAUDE.md set a linker through the environment, which the check allows in no file. Rule: a document says such a step in words; before a push that adds commands to a document, run `python3 -I .github/scripts/unsafe_policy.py --static-only` (about a minute).

## Open causes
- **A stalled checkout:** three times between 2026-12-25T23:47Z and 2026-12-26T05:45Z. A short limit and a second try are merged (X-ci-steady); closed once a stall has been seen to recover.
- **The runner guard's own test hit its five-minute limit once** (2026-12-27), on a runner about ten times slower than usual; the same commit passed in 28 s beside it. One re-run passed. Look at the limit if it happens again.
