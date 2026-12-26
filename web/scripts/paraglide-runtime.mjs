// Paraglide's own runtime carries locale-by-URL patterns, cookies, custom strategies and redirects:
// 1.1 KB of every first load (§10.1). Lodestar's locale is a client setting (src/lib/i18n), so the
// browser build gets this instead: the same exports the app and the messages use, and nothing else.
// A named import of any other export stops the build. `paraglide-runtime.test.ts` compares the two, and
// fails when an update changes Paraglide's side. Dev, unit tests and the server build use Paraglide's.
import { readFileSync } from 'node:fs';
import { normalizePath } from 'vite';

/**
 * @param {{ baseLocale: string, locales: string[] }} settings
 * @returns {string} the module's code
 */
export const slimRuntime = ({ baseLocale, locales }) => `
export const baseLocale = ${JSON.stringify(baseLocale)};
export const locales = ${JSON.stringify(locales)};
export const experimentalStaticLocale = undefined;
let current = baseLocale;
export const getLocale = () => current;
// Never reloads the page: src/lib/i18n is the only caller, and asks for none.
// Keeps what it's given: that caller passes a locale it has checked.
export const setLocale = (locale) => void (current = locale);
export const isLocale = (locale) => locales.includes(locale);
`;

/** @param {string} [project] @returns {import('vite').Plugin} */
export function slimParaglide(project = './project.inlang') {
	let swapped = false;
	return {
		name: 'lodestar-slim-paraglide',
		apply: 'build',
		enforce: 'pre',
		applyToEnvironment: (environment) => environment.name === 'client',
		transform(_code, id) {
			if (!normalizePath(id).endsWith('/src/lib/paraglide/runtime.js')) return null;
			swapped = true;
			const settings = JSON.parse(readFileSync(`${project}/settings.json`, 'utf8'));
			return { code: slimRuntime(settings), map: null };
		},
		generateBundle() {
			if (!swapped) this.error("slim-paraglide: Paraglide's runtime isn't in the build any more");
		}
	};
}
