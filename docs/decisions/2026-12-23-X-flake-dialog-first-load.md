# X-flake-dialog-first-load decisions

Only the unit tests' settings change (`web/vite.config.ts`); no app code and no test.

- **What the first dialog waits for:** its component is loaded on the first click, inside a test's 10 s wait. It brings in Bits UI, which is hundreds of small modules, and every test file loads them again. The dialog itself isn't slow.
- **Vitest now bundles Bits UI** (`test.deps.optimizer.client`), so a test file loads a few files instead. The bundle is kept in `node_modules/.vite` until the installed packages or the settings change. That covers every dialog, menu and sheet, in every test file, with no line to remember in a new one. The other way was an import at the top of each of about 30 test files.
- **Svelte's client entries are bundled with it.** Bundled and unbundled code must share one Svelte. The Svelte plugin adds them to Vite's `optimizeDeps.include`, so Bits UI is listed there too: an `include` under `test.deps` would replace the plugin's list, and then every test of a dialog fails.
- **No timeout changes.**
- **Measured** on 4 cores, with 12 busy loops beside the Updates, Connections and companions tests, each round from an empty cache. The slowest first load of a dialog in 12 rounds before the change and 6 after:

  | Dialog            | Before | After |
  | ----------------- | ------ | ----- |
  | Companion install | 13.8 s | 0.9 s |
  | Password          | 8.5 s  | 0.4 s |
  | Confirmation      | 9.8 s  | 0.4 s |

  One of the 12 rounds failed before the change (the companions' install confirmation, as first seen), none of the 6 after.

- **Beside a Rust build on every core,** five full runs passed with the first form of this change, which listed Svelte's entries by hand and bundled the same ones. They took 379 to 406 s. Three runs without it passed too, in 426 to 444 s, so these runs alone don't show the difference.
