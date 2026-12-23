// Every request to the API carries the page's own value, and every download link asks for a ticket:
// a scan of the source, so one that forgets fails here.
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { expect, it } from 'vitest';

const SRC = join(process.cwd(), 'src');
const files = readdirSync(SRC, { recursive: true })
	.map(String)
	.map((f) => f.replaceAll('\\', '/'))
	.filter((f) => /\.(ts|svelte)$/.test(f) && !/\.(test|d)\.ts$|\/(paraglide|testing)\//.test(f));
const source = (f: string) =>
	readFileSync(join(SRC, f), 'utf8')
		.replace(/<!--[^]*?-->/g, '')
		.replace(/^\s*(\/\/|\*|\/\*).*$/gm, '');

/** The files that call the browser's `fetch` itself, how often, and why. */
const BARE: Record<string, [count: number, why: string]> = {
	'lib/api/client.ts': [1, '`pageFetch` itself'],
	'lib/features/search/live/live.svelte.ts': [1, 'a closing tab: adds the value, no retry'],
	'lib/i18n/boot.ts': [1, 'adds the value; the client would grow the first load'],
	'routes/+layout.ts': [1, 'adds the value; the client would grow the first load'],
	'lib/shell/status.svelte.ts': [1, 'open route: asks only whether the server answers'],
	'lib/features/auth/notice.ts': [1, 'open route: the Legal Notice'],
	'lib/features/auth/token.ts': [1, 'open route: checks the setup token'],
	'lib/features/appearance/themes.ts': [1, 'a static file'],
	'lib/features/settings/about/Licences.svelte': [1, 'a static file'],
	'lib/features/restart/RestartingPage.svelte': [1, '/healthz, which is open'],
	'lib/shell/stale.ts': [1, 'a static file'],
	'lib/shell/reach.ts': [1, 'a static file']
};

it('no other file calls `fetch` itself: use `api` or `pageFetch`', () => {
	const found: Record<string, number> = {};
	for (const f of files) {
		// A call, or `fetch` as a default (`= fetch`); not `x.fetch(`, `pageFetch(` or a `fetch:` key.
		const n = source(f).match(/(?<![\w.$])fetch\(|=\s*fetch\b(?!\()/g)?.length;
		if (n) found[f] = n;
	}
	expect(found).toEqual(Object.fromEntries(Object.entries(BARE).map(([f, [n]]) => [f, n])));
	for (const [f, [, why]] of Object.entries(BARE))
		if (why.startsWith('adds') || why.includes('adds the value'))
			expect(source(f), f).toMatch(/X-Lodestar-Page|\[PAGE\]/);
});

/** Each `<a …>` tag's text, braces and quotes balanced. */
function anchors(text: string): string[] {
	const out: string[] = [];
	for (const m of text.matchAll(/<a\s/g)) {
		let depth = 0;
		let end = m.index;
		for (; end < text.length; end++) {
			if (text[end] === '{') depth++;
			else if (text[end] === '}') depth--;
			else if (text[end] === '>' && depth === 0) break;
		}
		out.push(text.slice(m.index, end));
	}
	return out;
}

it('every download link asks for a ticket', () => {
	const links = files
		.filter((f) => f.endsWith('.svelte'))
		.flatMap((f) => anchors(source(f)).map((a) => ({ f, a })))
		.filter(({ a }) => /\sdownload(\s|=|$)/.test(a));
	expect(links.map(({ f }) => f.split('/').at(-1)).sort()).toEqual([
		'Bitmagnet.svelte',
		'ChartPanel.svelte',
		'LogFiles.svelte',
		'LogFiles.svelte',
		'Movement.svelte',
		'Overview.svelte',
		'StagePage.svelte',
		'StagePage.svelte',
		'StagePage.svelte'
	]);
	for (const { f, a } of links) expect(a, f).toMatch(/onclick=\{(ticketed\}|[^]*\bticketed\(e\))/);
	// And none is left without the attribute.
	for (const f of files.filter((f) => f.endsWith('.svelte')))
		for (const a of anchors(source(f)))
			if (/\/api\/v1\/|csvHref|EXPORT_URL|archiveHref|fileHref/.test(a))
				expect(a, f).toMatch(/ticketed/);
});
