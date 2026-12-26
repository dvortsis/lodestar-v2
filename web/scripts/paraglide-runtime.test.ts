// The browser build swaps Paraglide's runtime for a small one (paraglide-runtime.mjs). These hold the
// two together: an update of Paraglide that changes what the app uses fails here.
import { createHash } from 'node:crypto';
import { existsSync, readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { parseAst } from 'vite';
import { beforeAll, describe, expect, it } from 'vitest';
import settings from '../project.inlang/settings.json';
import * as real from '../src/lib/paraglide/runtime.js';
import { slimParaglide, slimRuntime } from './paraglide-runtime.mjs';

type Runtime = Pick<
	typeof real,
	'baseLocale' | 'locales' | 'experimentalStaticLocale' | 'getLocale' | 'setLocale' | 'isLocale'
>;
const code = slimRuntime(settings);
let slim: Runtime;
beforeAll(async () => {
	slim = (await import(
		/* @vite-ignore */ `data:text/javascript,${encodeURIComponent(code)}`
	)) as Runtime;
});

const src = join(import.meta.dirname, '../src');
const files = (readdirSync(src, { recursive: true }) as string[])
	.map((f) => f.replaceAll('\\', '/'))
	.filter((f) => /\.(ts|js|svelte)$/.test(f) && !/\.test\.ts$|\.d\.ts$/.test(f));
/** What is imported from Paraglide's runtime, by the file that does it. Vitest's messages are one file a
 * language, the build's one file a message; a name only those import stops the build itself. */
const imports = files.flatMap((file) => {
	const text = readFileSync(join(src, file), 'utf8');
	return [
		...text.matchAll(/^\s*(?:import|export)\s+([^;'"]*?)\s+from\s+['"]([^'"]*runtime\.js)['"]/gm)
	]
		.filter(([, , from]) => file.startsWith('lib/paraglide/') || from!.includes('paraglide/'))
		.map(([, names]) => ({ file, names: names! }));
});

describe('the small Paraglide runtime', () => {
	it('has every export the app and the messages import, and no other', () => {
		expect(imports.length).toBeGreaterThan(1); // the messages' own files are in the list
		const used = new Set<string>();
		for (const { file, names } of imports) {
			if (file === 'lib/paraglide/server.js') continue; // no part of the browser build
			expect(names, file).toMatch(/^\{[^}]*\}$/); // never whole: each name can be checked
			for (const n of names.slice(1, -1).split(','))
				if (n.trim()) used.add(n.trim().split(/\s+as\s+/)[0]!);
		}
		expect(Object.keys(slim).sort()).toEqual([...used].sort());
	});

	it('is used by the messages and lib/i18n alone, which never asks for a reload', () => {
		const app = imports.filter(({ file }) => !file.startsWith('lib/paraglide/'));
		expect(app.map(({ file }) => file)).toEqual(['lib/i18n/locale.svelte.ts']);
		const calls = readFileSync(join(src, app[0]!.file), 'utf8').match(/setLocale\([^)]*\)/g);
		expect(calls).toEqual(['setLocale(locale, { reload: false })']);
		// A dynamic import would get past the build, which only checks names it can see.
		for (const file of files.filter((f) => !f.startsWith('lib/paraglide/')))
			expect(readFileSync(join(src, file), 'utf8'), file).not.toMatch(
				/import\(\s*['"][^'"]*paraglide\/runtime/
			);
	});

	it('answers as Paraglide does', async () => {
		expect(slim.baseLocale).toBe(real.baseLocale);
		expect(slim.locales).toEqual(real.locales);
		expect(slim.experimentalStaticLocale).toBe(real.experimentalStaticLocale);
		expect(real.strategy).toEqual(['globalVariable', 'baseLocale']);
		expect(slim.getLocale()).toBe(real.getLocale()); // before anything is set
		for (const locale of ['zh', 'en', 'zh'] as const) {
			await real.setLocale(locale, { reload: false });
			await slim.setLocale(locale, { reload: false });
			expect(slim.getLocale()).toBe(real.getLocale());
			expect(slim.getLocale()).toBe(locale);
		}
		for (const value of ['en', 'zh', 'ZH', 'zh-CN', 'fr', '', null, undefined, 1, {}])
			expect(slim.isLocale(value), String(value)).toBe(real.isLocale(value));
	});

	it("Paraglide's side is the one this was written against", () => {
		const file = join(src, 'lib/paraglide/runtime.js');
		expect(existsSync(file)).toBe(true);
		const text = readFileSync(file, 'utf8');
		// Its functions by name, exported or not. Its constants (the locales, the strategies) are
		// compared by value above.
		const functions = new Map<string, string>();
		for (const node of parseAst(text).body) {
			const decl = node.type === 'ExportNamedDeclaration' ? node.declaration : node;
			const code = text.slice(node.start, node.end);
			if (decl?.type === 'FunctionDeclaration' && decl.id) functions.set(decl.id.name, code);
			if (decl?.type === 'VariableDeclaration')
				for (const d of decl.declarations)
					if (d.id.type === 'Identifier' && /Function/.test(d.init?.type ?? ''))
						functions.set(d.id.name, code);
		}
		// The ones the app uses, and all they call in turn: `getLocale` leaves the choice to a helper.
		const reached = new Set(Object.keys(slim).filter((name) => functions.has(name)));
		expect([...reached].sort()).toEqual(['getLocale', 'isLocale', 'setLocale']);
		for (const name of reached)
			for (const [word] of functions.get(name)!.matchAll(/[\w$]+/g))
				if (functions.has(word)) reached.add(word);
		expect(reached).toContain('resolveLocaleWithStrategies');
		const parts = [...reached].map((name) => functions.get(name)!);
		const digest = createHash('sha256')
			.update(parts.sort().join('\n').replace(/\s+/g, ' '))
			.digest('hex');
		expect(
			digest.slice(0, 16),
			"Paraglide's code behind an export the app uses has changed. Read it again, change " +
				'slimRuntime (scripts/paraglide-runtime.mjs) if it now does more, then put the new digest here.'
		).toBe('81e28ed18552d12f');
	});

	it('stops the build when the runtime it replaces is gone', () => {
		const plugin = slimParaglide();
		const fail = (message: string) => {
			throw new Error(message);
		};
		const end = () => (plugin.generateBundle as (this: unknown) => void).call({ error: fail });
		expect(end).toThrow(/isn't in the build/);
		const transform = plugin.transform as (c: string, id: string) => { code: string } | null;
		expect(transform('', '/web/src/lib/i18n/runtime.js')).toBeNull();
		expect(transform('', '/web/src/lib/paraglide/runtime.js')?.code).toBe(code);
		expect(end).not.toThrow();
	});
});
