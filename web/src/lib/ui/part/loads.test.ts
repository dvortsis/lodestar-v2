// Every `import()` in the app says what happens when it can't load (X-part-missing-b): an uncaught
// one leaves a gap that nothing explains. Handled is: `part(import(…))`, a `.catch(…)` or a second
// argument to `.then(…)` in its chain, an `await` in a `try` with a `catch`, or `{#await}` with
// `{:catch}` (`opened(import(…))` too). A function that only hands the promise on (`load: () => import(…)`) passes here: its
// caller has to catch, which this can't see.
import { readdirSync, readFileSync } from 'node:fs';
import { join } from 'node:path';
import { parse } from 'svelte/compiler';
import { describe, expect, it } from 'vitest';

type Node = { type: string; start: number; [key: string]: unknown };
const isNode = (v: unknown): v is Node => !!v && typeof (v as Node).type === 'string';
const FUNCTION = /Function/;

/** Whether the promise at the end of `path` (the root first) has someone to catch it. */
function handled(path: Node[]): boolean {
	for (let i = path.length - 1; i > 0; i--) {
		const node = path[i]!;
		const up = path[i - 1]!;
		if (up.type === 'AwaitBlock' && up.expression === node) return !!up.catch;
		// `import(…).then(…)`, `.catch(…)`: the call is the member's parent.
		if (up.type === 'MemberExpression' && up.object === node) {
			const call = path[i - 2];
			if (call?.type === 'CallExpression' && call.callee === up) {
				const name = (up.property as Node).name;
				if (name === 'catch' || (name === 'then' && (call.arguments as Node[]).length > 1))
					return true;
			}
		}
		if (up.type === 'CallExpression' && /^(part|opened)$/.test(String((up.callee as Node).name)))
			return true;
		if (up.type === 'TryStatement' && up.block === node && up.handler) return true;
		if (FUNCTION.test(up.type)) {
			// `(async () => { … })().catch(…)`: go on from the call.
			if ((path[i - 2]?.callee as Node | undefined) === up) continue;
			// Handed on by an arrow's own body or a `return`: up to the caller. An async function's body
			// that awaits it is not: nobody sees what it throws.
			if (up.body === node && node.type !== 'BlockStatement') return !hasAwait(path.slice(i));
			return path.slice(i).some((n) => n.type === 'ReturnStatement');
		}
	}
	return false;
}
const hasAwait = (path: Node[]) => path.some((n) => n.type === 'AwaitExpression');

/** The lines of `source`'s `import()`s that nobody catches. */
function uncaught(source: string, svelte: boolean): number[] {
	const text = svelte ? source : `<script lang="ts">${source}</script>`;
	const lines: number[] = [];
	const visit = (value: unknown, path: Node[]) => {
		if (Array.isArray(value)) return value.forEach((v) => visit(v, path));
		if (!isNode(value)) return;
		const here = [...path, value];
		if (value.type === 'ImportExpression' && !handled(here))
			lines.push(text.slice(0, value.start).split('\n').length);
		for (const [key, child] of Object.entries(value))
			if (typeof child === 'object' && key !== 'loc') visit(child, here);
	};
	visit(parse(text, { modern: true }), []);
	return lines;
}

/** Caught where this can't see it, each with where. */
const ELSEWHERE: Record<string, string> = {
	'lib/charts/LineChart.svelte': 'loaded.then(…, onerror)',
	'lib/features/search/query/Live.svelte': 'assisting.catch(…)',
	'lib/features/settings/form/dialogs.ts': 'ask() catches; the callers of askOrFail() each do',
	'lib/features/settings/form/save-key.ts': 'SettingsForm.svelte',
	'lib/features/settings/outputs/Torznab.svelte': 'run()',
	'lib/features/settings/security/confirm.ts': "each caller's own try, with the screen's message"
};
/** A route's `load`: SvelteKit shows the error page. */
const ROUTE = /^routes\/.*\+(page|layout)\.ts$/;

const SRC = join(import.meta.dirname, '../../..');
const files = readdirSync(SRC, { recursive: true, encoding: 'utf8' })
	.map((f) => f.replaceAll('\\', '/'))
	.filter(
		(f) =>
			/\.(ts|svelte)$/.test(f) && !/\.(test|gen|d)\.ts$|paraglide\/|testing\/|^dev-routes\//.test(f)
	);

describe('every part that loads on demand', () => {
	it('is caught when it cannot load', () => {
		const found = files.flatMap((f) => {
			const source = readFileSync(join(SRC, f), 'utf8');
			if (!/\bimport\(/.test(source) || ROUTE.test(f) || f in ELSEWHERE) return [];
			return uncaught(source, f.endsWith('.svelte')).map((line) => `${f}:${line}`);
		});
		expect(found).toEqual([]);
	});

	it('the list of those caught elsewhere names no file that needs it no longer', () => {
		for (const f of Object.keys(ELSEWHERE))
			expect(uncaught(readFileSync(join(SRC, f), 'utf8'), f.endsWith('.svelte')), f).not.toEqual(
				[]
			);
	});

	it.each([
		["void import('./a').then((m) => use(m));", 1],
		["void import('./a').then(use, () => {});", 0],
		["import('./a').then(use).catch(fail);", 0],
		["void part(import('./a')).then(use);", 0],
		["async function f() { const m = await import('./a'); }", 1],
		["async function f() { try { await import('./a'); } catch { fail(); } }", 0],
		["async function f() { try { await import('./a'); } finally { done(); } }", 1],
		["async function f() { try { go(); } catch { await import('./a'); } }", 1],
		[
			"async function f() { try { x(() => { void import('./a').then(use); }); } catch { fail(); } }",
			1
		],
		["export const load = () => import('./a');", 0],
		["void (async () => { await import('./a'); })().catch(fail);", 0],
		["void (async () => { await import('./a'); })();", 1]
	])('%s', (source, n) => {
		expect(uncaught(source, false)).toHaveLength(n);
	});

	it('looks into markup', () => {
		const block = "{#await import('./A.svelte') then { default: A }}<A />";
		expect(uncaught(`${block}{/await}`, true)).toHaveLength(1);
		expect(uncaught(`${block}{:catch}<p>gone</p>{/await}`, true)).toHaveLength(0);
	});
});
