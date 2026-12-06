// DR-a-04: until the lazy status module loads (first interaction, or 30 s), the top bar's pill is a
// neutral "Crawler status", never "Connecting…": the server is connected the whole time. The pill
// can load before the test looks (a slow runner), so an observer installed before the page's own
// scripts records every state and word the pill shows. Name ends in `routes.test.ts` so the `core`
// project runs it.
import { crawlerEvent, engage, liveEvents } from './support/events-server';
import { expect, test } from './support/test';

declare global {
	interface Window {
		__pillSeen?: string[];
		__pillWidths?: number[];
	}
}

test('the stand-in pill says "Crawler status", never "Connecting…", while the server is connected', async ({
	page,
	go
}) => {
	await page.addInitScript(() => {
		const seen = (window.__pillSeen = [] as string[]);
		const widths = (window.__pillWidths = [] as number[]);
		const look = () => {
			const pill = document.querySelector('[data-testid="status-pill"]');
			if (!pill) return;
			const word = pill.querySelector('[data-testid="status-pill-text"]')?.textContent ?? '';
			const entry = `${pill.getAttribute('data-state')}|${word}`;
			const width = Math.round(pill.getBoundingClientRect().width);
			if (!widths.includes(width)) widths.push(width);
			if (!seen.includes(entry)) seen.push(entry);
		};
		new MutationObserver(look).observe(document, {
			subtree: true,
			childList: true,
			attributes: true,
			characterData: true
		});
	});
	await page.setViewportSize({ width: 1366, height: 800 });
	await liveEvents(page, crawlerEvent());
	await go('/search');
	await page.evaluate(() => document.fonts.ready);
	await engage(page);
	await expect(page.getByTestId('status-pill')).toHaveAttribute('data-state', 'crawling', {
		timeout: 10_000
	});
	const seen = await page.evaluate(() => window.__pillSeen ?? []);
	// The stand-in was on screen at some point, with the neutral word. "Connecting…" only ever
	// belongs to the loaded pill's real `connecting` state: not the stand-in, not `unknown` (stream
	// live, no snapshot yet).
	expect(seen).toContain('pending|Crawler status');
	expect(
		seen.filter((entry) => !entry.startsWith('connecting|') && entry.includes('Connecting'))
	).toEqual([]);
	// The pill keeps its width across the swap from stand-in to live pill (X-shell-pill-width).
	expect(await page.evaluate(() => window.__pillWidths ?? [])).toHaveLength(1);
});
