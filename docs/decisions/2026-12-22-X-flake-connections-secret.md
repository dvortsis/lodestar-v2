# X-flake-connections-secret decisions

- **The webhook test waits for its two buttons.** It read them once, right after a different element appeared, and on a busy machine they came later. That's how `Connections.test.ts` failed twice in a row on `main`.
- **Testing Library's waits last up to 10 s unless a call sets its own limit.** `web/vitest-setup.ts` sets `asyncUtilTimeout` to 10 s, for its `findBy…` and `waitFor`. The default is 1 s, against the repo's rule of at least 10 s (`CLAUDE.md`). With four copies of `Connections.test.ts` running at once, three failed in another test, which gave up on "Save changes" after that second. A wait still ends as soon as its condition holds. `src/lib/test-waits.test.ts` holds the setting.
- **Not covered:** vitest's own `vi.waitFor`, which keeps its 1 s default (about 39 calls in 11 files), and three waits with a limit of 2 s of their own. They're for a follow-up.
