// The daisyUI components that `app.css` excludes ship no CSS, so a class of one of them in src
// would render unstyled. This reads the `exclude` list and fails when such a class appears in a
// `class` attribute of a non-test source file (X-first-view-headroom).
import { readdirSync, readFileSync, statSync } from 'node:fs';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';

const SRC = join(__dirname, '..');

/**
 * The classes each excluded component would style. `bare` ones also read as ordinary words
 * (`list`, `step`, `tab`, `card`, aria values, role names), so they count only inside a class
 * attribute, a `class:` directive or a `*Class` prop; the daisyUI-only `parts` (`tabs-lift`,
 * `card-body`, `list-row`, `join-item`) count in any string literal, so a class map or helper in a
 * .ts file is caught too. Bare `filter` and `collapse` are also Tailwind utilities and are not
 * checked bare.
 */
const CLASSES: Record<string, { bare?: RegExp; parts?: RegExp }> = {
	countdown: { bare: /^countdown$/ },
	steps: { bare: /^(steps|step)$/, parts: /^(steps|step)-.+$/ },
	swap: { bare: /^swap$/, parts: /^swap-.+$/ },
	stat: { bare: /^stats?$/, parts: /^stat-.+$/ },
	tab: { bare: /^tabs?$/, parts: /^tabs?-(?!\d|size).+$/ },
	collapse: { parts: /^collapse-.+$/ },
	join: { bare: /^join$/, parts: /^join-.+$/ },
	kbd: { bare: /^kbd$/, parts: /^kbd-.+$/ },
	list: { bare: /^list$/, parts: /^(list-row|list-col-.+)$/ },
	tooltip: { bare: /^tooltip$/, parts: /^tooltip-.+$/ },
	card: { bare: /^card$/, parts: /^card-.+$/ },
	filter: { parts: /^filter-reset$/ },
	// X-ctl-geometry. `loading` and `status` are also ordinary words in class expressions (a
	// `loading` prop, `status-env` markers), so only daisyUI's own modifiers count for them.
	aura: { bare: /^aura$/ },
	skeleton: { bare: /^skeleton$/ },
	label: { bare: /^label$/, parts: /^floating-label$/ },
	loading: { parts: /^loading-(?:spinner|dots|ring|ball|bars|infinity|xs|sm|md|lg|xl)$/ },
	status: {
		parts: /^status-(?:primary|secondary|accent|neutral|info|success|warning|error|xs|sm|md|lg|xl)$/
	},
	// Excluded earlier because Tailwind matched the bare words (`footer` props, `--drawer-*` tokens);
	// their own tokens (`drawer-width`, `menu-result`) are not daisyUI classes. Not checked.
	menu: {},
	modal: {},
	drawer: {},
	footer: {}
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
			if (path !== join(SRC, 'lib', 'api') && name !== 'paraglide') sources(path, out);
		} else if (/\.(svelte|ts|js|html)$/.test(name) && !/\.(test|spec)\.ts$|\.d\.ts$/.test(name)) {
			out.push(path);
		}
	}
	return out;
}

const SPLIT = /[\s${}?:'"`()|&,;\\]+/;
const tokens = (value: string) => value.split(SPLIT).filter(Boolean);

/** The text of a `{…}` value starting at `open`, braces balanced (template `${}` included). */
function braced(text: string, open: number): string {
	let depth = 0;
	for (let i = open; i < text.length; i++) {
		if (text[i] === '{') depth++;
		else if (text[i] === '}' && --depth === 0) return text.slice(open + 1, i);
	}
	return text.slice(open + 1);
}

/** Tokens in class attributes: `class="…"`, `class='…'`, `class={…}`, `itemClass=…`, `class:token`. */
function attributeTokens(text: string): string[] {
	const out: string[] = [];
	for (const m of text.matchAll(/\b\w*[cC]lass(?:Name)?\s*=\s*(["'{])/g)) {
		const start = m.index + m[0].length - 1;
		if (m[1] === '{') {
			// Only the string literals of an expression and the keys of an object: not identifiers.
			const expr = braced(text, start);
			for (const lit of expr.matchAll(/'([^']*)'|"([^"]*)"|`([^`]*)`/g))
				out.push(...tokens(lit[1] ?? lit[2] ?? lit[3] ?? ''));
			for (const key of expr.matchAll(/[{,]\s*([\w-]+)\s*:/g)) out.push(key[1]!);
		} else {
			out.push(...tokens(text.slice(start + 1, text.indexOf(m[1]!, start + 1))));
		}
	}
	for (const m of text.matchAll(/\bclass:([\w-]+)/g)) out.push(m[1]!);
	return out;
}

/** Every token of every string literal in a file (and markup attribute values). */
function literalTokens(text: string): string[] {
	const out: string[] = [];
	for (const m of text.matchAll(/'([^'\n]*)'|"([^"\n]*)"|`([^`]*)`/g))
		out.push(...tokens(m[1] ?? m[2] ?? m[3] ?? ''));
	return out;
}

export function uses(text: string, names: string[]): string[] {
	const attr = attributeTokens(text);
	const all = literalTokens(text);
	const found: string[] = [];
	for (const name of names) {
		const { bare, parts } = CLASSES[name]!;
		for (const t of attr) if (bare?.test(t) || parts?.test(t)) found.push(`${t} (${name})`);
		for (const t of all) if (parts?.test(t)) found.push(`${t} (${name})`);
	}
	return found;
}

describe('where app.css looks for classes', () => {
	it('is src alone, without its tests and docs', () => {
		const css = readFileSync(join(SRC, 'app.css'), 'utf8');
		expect(css).toContain("@import 'tailwindcss' source('.');");
		expect([...css.matchAll(/^@source (.+);$/gm)].map((m) => m[1])).toEqual([
			'not "./**/*.md"',
			'not "./dev-routes"',
			'"./routes/dev"',
			'not "./**/*.test.ts"'
		]);
	});
});

describe('app.css daisyUI excludes', () => {
	it('lists components this test knows the classes of', () => {
		for (const name of excluded()) expect(CLASSES, name).toHaveProperty(name);
	});

	it('uses no class of an excluded component in src', () => {
		const used: string[] = [];
		const names = excluded();
		for (const file of sources(SRC))
			for (const hit of uses(readFileSync(file, 'utf8'), names))
				used.push(`${file.slice(SRC.length + 1)}: ${hit}`);
		expect(used, 'remove the component from `exclude` in app.css').toEqual([]);
	});

	it('catches a use in the patterns the code has', () => {
		const names = Object.keys(CLASSES).filter((n) => n !== 'menu');
		const hits = (text: string) => uses(text, names).map((h) => h.split(' ')[0]);
		expect(hits('<div class="flex tab {x}">')).toContain('tab');
		expect(hits('<div class={`btn ${x} tabs-lift`}>')).toContain('tabs-lift');
		expect(hits('<div class={{ card: active }}>')).toContain('card');
		expect(hits('<X itemClass="join" />')).toContain('join');
		expect(hits("export const V = { a: 'card-body p-4' };")).toContain('card-body');
		expect(hits('<div class={x ? "kbd" : ""}>')).toContain('kbd');
		// Not classes: aria values, role names, view names, Tailwind utilities.
		expect(hits(`<ul aria-autocomplete="list" role='tab' data-view="list"> {step}`)).toEqual([]);
		expect(hits('<ul class="list-disc tab-4 filter collapse">')).toEqual([]);
	});
});
