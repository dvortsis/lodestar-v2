# X-search-route-room decisions

The Search route's JS was within 230 B of §10.1's cap of 45 KB. X-va-search-bar-open uses that up, and 1.0 will still need fixes there. The runner asked for room without a visible change (2026-12-25).

- **The browser build has a small runtime in place of Paraglide's** (`web/scripts/paraglide-runtime.mjs`). Paraglide's carries locale-by-URL patterns, cookies, custom strategies and redirects; Lodestar's locale is a setting it applies itself (`web/src/lib/i18n`). The small one has the six exports the app and the messages use, so a named import of any other stops the build, and a test rejects the other kinds.
  - Unit tests, dev and the server build keep Paraglide's own. `paraglide-runtime.test.ts` holds the two together: same exports as used, same answers, and a digest of Paraglide's functions behind those exports, their helpers included, so an update that changes them fails until someone has read it.
  - The language shown stays as it was: a saved choice first, then the browser's, then English. `locale-boot.routes.test.ts` checks each on the built app.
- **Only the parts of `svelte` that SvelteKit's client uses are in the first load** (`kitSvelteNames` in `web/scripts/first-load.mjs`). The client takes the whole module apart in one statement, which kept every export. The build stops if that statement, or the client, isn't found.
- **Limits, each at the measured size plus 250 B:** the Search route's JS from 44,800 to 43,117 B (measured 42,867 B; `main` had 44,771 B), and the total first load from 81,857 to 80,192 B (measured 79,942 B; `main` had 81,845 B). The 250 B are there on purpose, for later fixes.

## What else could go

Upper estimates from the measured build, 2026-12-25:

- **Possible, after 1.0: about 2.7 KB of attribute code that only lazy parts use** (`{...rest}` on an element, `<select>` values, style objects). It's in one file of Svelte's with what the first view needs. Splitting that file at build time depends on Svelte's internals, so an update could break it.
- **Not worth its own work:** about 1.7 KB of stores, props helpers and the like in the vendor chunk, in many small pieces.
- **Not to be done:** loading the error page's "server can't be reached" check later (very roughly 1 KB). Someone whose server stops before their first interaction would get a page that doesn't reconnect by itself.
- **The Search page's own code** has only tens of bytes here and there.

- **Owns:** `web/scripts/{first-load,paraglide-runtime}.{mjs,test.ts}`, `web/vite.config.ts`, `web/e2e/locale-boot.routes.test.ts`, `web/src/lib/i18n/README.md`, two entries of `web/.size-limit.mjs`, its plan entry and placement, this file.
