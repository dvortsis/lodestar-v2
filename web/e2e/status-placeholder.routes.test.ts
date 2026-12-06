// DR-a-04: until the lazy status module loads (first interaction, or 30 s), the top bar's pill is a
// neutral "Crawler status", never "Connecting…": the server is connected the whole time. Name ends in
// `routes.test.ts` so the `core` project runs it.
import { crawlerEvent, engage, liveEvents } from './support/events-server';
import { expect, test } from './support/test';

test('an untouched page never says "Connecting…" while the server is connected', async ({
	page,
	go
}) => {
	await liveEvents(page, crawlerEvent());
	await go('/search');
	await expect(page.locator('main#main')).toBeAttached();
	const pill = page.getByTestId('status-pill');
	await expect(pill).toHaveAttribute('data-state', 'pending', { timeout: 10_000 });
	await expect(page.getByTestId('status-pill-text')).toHaveText('Crawler status');
	await expect(pill).not.toContainText('Connecting');
	await expect(pill).toContainText('Crawler status. Open Insights.');

	// The first interaction loads the real pill, which shows a real state.
	await engage(page);
	await expect(pill).toHaveAttribute('data-state', 'crawling', { timeout: 10_000 });
});
