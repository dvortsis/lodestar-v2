# X-search-style-retry decisions

- **What failed:** when one of the results' stylesheets didn't load, Search's own second try showed the results without it until a reload. Every lazily loaded part has the same loader, dialogs included.
- **Cause:** Vite's preload helper. In 8.3.5 it counts a stylesheet that failed as handled, and takes the failed link still in the page for a loaded one, so the next try succeeds without the file.
- **Fix: Vite 8.3.5 → 8.4.5, no code of ours** (runner). 8.4.0 repairs it ("support retrying failed CSS preloads", vitejs/vite#23710): the file is asked for again, and its new link takes the failed one's place. No 8.3.x has the repair. 8.4.6 was hours old, so it isn't used.
- **What else 8.3.6 to 8.4.5 brings to our build:** the bundler moves from Rolldown 1.2.15 to 1.5.1, so chunks change. Empty stylesheets aren't written any more, and a new build target (es2026) is only offered, not used. The browser targets, the split of stylesheets and the dev and preview servers' host rules stay as they were.
- **One default does change: one Vite command of a kind per checkout.** From 8.4, a second `dev`, `preview` or `build` in the same folder and mode stops with "Found another Vite preview process", whatever its port. So two Playwright runs at once need two worktrees; another `PW_PORT` alone isn't enough any more (`web/e2e/README.md`). Nothing of ours starts two at once: each CI job has its own checkout and one server at a time, Lighthouse's two runs follow each other, and the longer-words check serves a scratch copy. A lock left by a killed server is cleared by the next one. `--bypass-lock` isn't used.
- **The lock file moves only what Vite needs:** `vite`, `rolldown` with its platform packages and `@oxc-project/types`, `postcss` 8.5.35 and `source-map-js` 1.3.0. New are two optional packages, for WebAssembly and for Windows (`@rolldown/binding-wasm32-wasi`, `napi-windows-process-start-time`). No new install script.
- **Builds stay reproducible:** repeated builds of one commit gave the same files, byte for byte.
- **Sizes** (`npm run size:ci`, runner §2.26), against `main` at a910b814 with 8.3.5:

  | Entry | 8.3.5 | 8.4.5 | Limit |
  |---|---|---|---|
  | Search route JS | 45,113 B | 44,780 B | 45,120 → 44,800 B |
  | Total first load | 82,006 B | 81,672 B | 100 KB → 81,728 B |
  | Detail drawer | 29,003 B | 29,027 B | 29,003 → 29,027 B |
  | Insights stage pages | 31,865 B | 31,884 B | 31,872 → 31,884 B |
  | Help route | 13,260 B | 13,276 B | 13,260 → 13,276 B |
  | Search Block settle | 600 B | 603 B | 600 → 603 B |

  The two lowered ones keep what was saved from being lost unseen. §10.1's budget for the first load stays 100 KB.
- **Tests** (`e2e/ui-checks/chunk-load.routes.test.ts`): a stylesheet that failed is asked for again, applies, and is in the page once; one that fails twice keeps the alert and never shows bare results (it waits for Vite's own report of the second failure); two parts that share a stylesheet, the second asking while the first waits, both fail with it and both work on the next try. All three fail with 8.3.5.
- **`2026-12-23-X-search-retry-focus.md` says Vite doesn't ask for a failed stylesheet again.** That was 8.3.5. Its focus rule and its tests stay.
