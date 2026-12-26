# lib/i18n

Locale selection and the shared messages. How features add messages: `web/README.md` → Messages.

- `locale.svelte.ts`: `initLocale(setting)`, `currentLocale()`, `resolveLocale()`.
- `messages/{en,zh}.json`: shared strings (glossary terms, `common_*`).
- Compiled Paraglide output goes to `src/lib/paraglide/` (generated, gitignored).
- The browser build swaps Paraglide's runtime for a small one with the same exports (`scripts/paraglide-runtime.mjs`). Only `locale.svelte.ts` imports it; a new import from `$lib/paraglide/runtime.js` needs its export there first.
