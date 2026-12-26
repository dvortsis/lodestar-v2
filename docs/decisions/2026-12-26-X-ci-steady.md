# X-ci-steady decisions

- **A stalled checkout is tried once more.** In the `changes` jobs of `ci.yml`, `web.yml` and `e2e.yml` the checkout normally takes 12 to 32 s (84 runs, 2026-12-26). It now gets 2 minutes, then one second try of 2 minutes with the same pinned action. The job is red only if both fail.
- **Those jobs' limits fit both tries:** 8 minutes in `web.yml` and `e2e.yml`, 10 in `ci.yml`, whose job has more checks of its own.
- **A size limit sits at least 100 B above what CI measures on `main`** (runner, `docs/owner-decisions.md` §2.26). `main` moves between a branch's last merge and its CI run, so a limit at the measured size turned unrelated pull requests red. 77 limits go up, each by at most 107 B. The others already have the room and stay as they are. `npm run size:ci` on `main` gives CI's numbers: they were equal on every entry CI prints to the byte (65, at 3fdb2ef39).
- **The two totals keep their limits:** Search route JS (43.65 kB) and Total first load (80.73 kB). Both stay under the plan's figures (`docs/architecture.md` §10.1).
