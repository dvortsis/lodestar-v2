// Holds, or fails, the one chunk a module is in, and lets every other script pass: the shell and the
// page still load theirs meanwhile. The build writes which chunk that is (`chunkGraph`,
// scripts/first-load.mjs).
import { readFileSync } from 'node:fs';
import { expect, type Page } from '@playwright/test';

/** The file of the one chunk `module` is in, as its URL ends. */
export function chunkFile(module: string): string {
	const graph = JSON.parse(
		readFileSync(new URL('../../.svelte-kit/output/chunk-graph.json', import.meta.url), 'utf8')
	) as { chunks: Record<string, { modules: string[] }> };
	const files = Object.keys(graph.chunks).filter((file) =>
		graph.chunks[file]!.modules.some((id) => id.replaceAll('\\', '/').endsWith(`/web/${module}`))
	);
	expect(files, `the chunk with ${module}`).toHaveLength(1);
	return files[0]!;
}

/** `module`: a path from web/. */
export async function chunk(page: Page, module: string) {
	const file = chunkFile(module);
	const held: ((pass: boolean) => void)[] = [];
	const gate = {
		mode: 'pass' as 'pass' | 'hold' | 'fail',
		/** How often it was asked for while held or failed. */
		asked: 0,
		/** Lets it pass; what was held has arrived once this resolves. */
		release: async () => {
			gate.mode = 'pass';
			const waiting = held.splice(0);
			if (!waiting.length) return;
			const loaded = page.waitForEvent('requestfinished', (r) => r.url().endsWith(file));
			waiting.forEach((go) => go(true));
			await loaded;
		},
		/** Fails what was held, and what is asked for from now on. */
		refuse: () => {
			gate.mode = 'fail';
			held.splice(0).forEach((go) => go(false));
		}
	};
	await page.route(`**/${file}`, async (route) => {
		if (gate.mode === 'pass') return route.fallback();
		gate.asked++;
		if (gate.mode === 'fail') return route.abort();
		const pass = await new Promise<boolean>((go) => held.push(go));
		return pass ? route.fallback() : route.abort();
	});
	return gate;
}
