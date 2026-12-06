// The daisyUI components that `app.css` excludes ship no CSS, so a class of one of them in src
// would render unstyled. This reads the `exclude` list and fails when such a class appears in a
// `class` attribute of a non-test source file (X-first-view-headroom).
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const SRC = join(__dirname, '..');

/** The classes each excluded component would style. Bare `filter` and `collapse` are also Tailwind
 * utilities (`filter: …`, `visibility: collapse`), so only daisyUI's own parts are matched there. */
const CLASSES: Record<string, RegExp> = {
	countdown: /^countdown$/,
	steps: /^(steps|step)(-.+)?$/,
	swap: /^swap(-.+)?$/,
	stat: /^stats?(-.+)?$/,
	tab: /^tabs?(-.+)?$/,
	collapse: /^collapse-.+$/,
	join: /^join(-.+)?$/,
	kbd: /^kbd(-.+)?$/,
	list: /^(list|list-row|list-col-.+)$/,
	tooltip: /^tooltip(-.+)?$/,
	card: /^card(-.+)?$/,
	filter: /^filter-reset$/,
	menu: /^menu(-.+)?$/,
	modal: /^modal(-.+)?$/,
	drawer: /^drawer(-.+)?$/,
	footer: /^footer(-.+)?$/
};

function excluded(): string[] {
	const css = readFileSync(join(SRC, 'app.css'), 'utf8');
	const list = /exclude:\s*([^;]+);/.exec(css)?.[1];
	if (!list) throw new Error('app.css has no daisyUI `exclude:` list');
	return list.split(',').map((s) => s.trim());
}

function sources(dir: string, out: string[] = []): string[] {
	for (const name of readdirSync(dir)) {
		const path = join(dir, name);
		if (statSync(path).isDirectory()) {
			if (name !== 'paraglide' && name !== 'api') sources(path, out);
		} else if (/\.(svelte|ts)$/.test(name) && !/\.(test|spec)\.ts$|\.d\.ts$/.test(name)) {
			out.push(path);
		}
	}
	return out;
}

/** Class tokens from `class="…"`, `class='…'`, `class={…}` (its string literals only, not its
 * identifiers) and `class:token` in a file. */
function classTokens(text: string): string[] {
	const tokens: string[] = [];
	const split = (value: string) => value.split(/[\s${}?:'"`()|&,]+/).filter(Boolean);
	for (const m of text.matchAll(/\bclass(?:Name)?\s*=\s*(?:"([^"]*)"|'([^']*)'|\{([^}]*)\})/g)) {
		if (m[3] === undefined) tokens.push(...split(m[1] ?? m[2] ?? ''));
		else
			for (const lit of m[3].matchAll(/'([^']*)'|"([^"]*)"|`([^`]*)`/g))
				tokens.push(...split(lit[1] ?? lit[2] ?? lit[3] ?? ''));
	}
	for (const m of text.matchAll(/\bclass:([\w-]+)/g)) tokens.push(m[1]!);
	return tokens;
}

describe('app.css daisyUI excludes', () => {
	it('lists components this test knows the classes of', () => {
		for (const name of excluded()) expect(CLASSES, name).toHaveProperty(name);
	});

	it('uses no class of an excluded component in src', () => {
		const used: string[] = [];
		const names = excluded();
		for (const file of sources(SRC)) {
			const tokens = classTokens(readFileSync(file, 'utf8'));
			for (const name of names) {
				const re = CLASSES[name]!;
				for (const token of tokens) {
					if (re.test(token)) used.push(`${file.slice(SRC.length + 1)}: ${token} (${name})`);
				}
			}
		}
		expect(used, 'remove the component from `exclude` in app.css').toEqual([]);
	});

	it('would catch a use', () => {
		expect(classTokens("<div class=\"flex tab tabs-lift {x ? 'card' : ''}\">")).toEqual(
			expect.arrayContaining(['tab', 'tabs-lift', 'card'])
		);
		expect(CLASSES.tab!.test('tabs-lift')).toBe(true);
		expect(CLASSES.list!.test('list-disc')).toBe(false);
	});
});
