# X-flake-connections-secret decisions

- **Waits in the web unit tests last up to 10 s.** `web/vitest-setup.ts` sets Testing Library's `asyncUtilTimeout` to 10 s, for `findBy…` and `waitFor` alike. The default is 1 s, against the repo's rule of at least 10 s (`CLAUDE.md`), and the first render of a large screen passes it on a busy machine: `Connections.test.ts` failed twice in a row on `main`, and three of four copies failed when run at once. A wait still ends as soon as its condition holds, so passing tests take no longer. `src/lib/test-waits.test.ts` holds the setting.
- **The webhook test waits for its two buttons** instead of reading them once, right after a different element appeared.
