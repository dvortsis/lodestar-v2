// Regex in the query bar (RX-2; architecture §10.4, UI review 02 §5.2), against the mock: the
// pattern's token style, the error line for a refused pattern, the "Stopped after 2 s" banner with
// the count marked "≈", and the Syntax popover's pattern example. Name ends in `routes.test.ts` so
// the `core` project runs it.
import type { Page, Request } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { body, expect, hits, indexState, server } from './search-results.fixtures';
import { test } from './support/test';

const bar = (page: Page) => page.getByRole('combobox', { name: 'Search torrents' });

/** Types a query into the bar and runs it, as a user does. */
async function query(page: Page, text: string) {
	await bar(page).click();
	await page.keyboard.press('ControlOrMeta+a');
	await page.keyboard.type(text);
	await page.keyboard.press('Enter');
}

test('a pattern gets its own token style; name: stays a field', async ({ page, go, mock }) => {
	server(mock, () => body(hits(2)));
	mock.on('searchIndexState', indexState(5_000));
	await go('/search');
	await query(page, 'show name:/s\\d\\de\\d\\d/');
	await expect(bar(page).locator('.qt-regex')).toHaveText('/s\\d\\de\\d\\d/');
	await expect(bar(page).locator('.qt-field')).toHaveText('name:');
	// Plain slashes stay words.
	await query(page, 'tv / movies');
	await expect(bar(page).locator('.qt-regex')).toHaveCount(0);
});

test('a refused pattern shows on the error line with its reason, marked in the bar', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(2)));
	mock.on('searchIndexState', indexState(5_000));
	// The server's refusal for this pattern, at its span (RX-1's `regex_syntax`).
	mock.on('parseQuery', (request: Request) => {
		const q = new URL(request.url()).searchParams.get('q') ?? '';
		const at = Buffer.byteLength(q.slice(0, q.indexOf('/')));
		return {
			status: 400,
			body: {
				error: {
					code: 'query_syntax',
					reason: 'regex_syntax',
					message: 'regex: unclosed group (regex_syntax)',
					field: 'q',
					start: at,
					end: Buffer.byteLength(q)
				}
			}
		};
	});
	await go('/search');
	await query(page, 'lantern /a(b/');
	await expect(bar(page)).toHaveAttribute('aria-invalid', 'true');
	await expect(page.locator('#search-query-message')).toContainText('(regex_syntax)');
	await expect(bar(page).locator('.qt-error')).toHaveText('/a(b/');
	await expectNoA11yViolations(page);
});

test('a search whose pattern ran out of time says so, with the count marked ≈', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3, stopped: true, stopped_after_secs: 2 }));
	mock.on('searchIndexState', indexState(5_000));
	await go('/search?q=%2Fmovie%2F');
	await expect(page.getByRole('status').filter({ hasText: 'Stopped after 2 s' })).toBeVisible();
	await expect(page.getByTestId('results-regex-stopped')).toHaveText(
		'Showing what matched so far. Narrow the pattern for a full count.'
	);
	await expect(page.getByTestId('results-count')).toContainText('≈');
	await expectNoA11yViolations(page);
});

test('a pattern that finished in time shows no banner and an exact count', async ({
	page,
	go,
	mock
}) => {
	server(mock, () => body(hits(3), { total: 3, stopped: false }));
	mock.on('searchIndexState', indexState(5_000));
	await go('/search?q=%2Fmovie%2F');
	await expect(page.getByTestId('results-count')).toBeVisible();
	await expect(page.getByTestId('results-count')).not.toContainText('≈');
	await expect(page.getByTestId('results-regex-stopped')).toHaveCount(0);
});

test('the Syntax popover offers a pattern, and Try runs it', async ({ page, go, mock }) => {
	server(mock, () => body(hits(2)));
	mock.on('searchIndexState', indexState(5_000));
	await go('/search');
	await bar(page).click();
	await page.getByRole('button', { name: 'Syntax' }).click();
	await page.getByRole('button', { name: /Try \/S0\[1-9\]E\\d\+\// }).click();
	await expect(bar(page).locator('.qt-regex')).toHaveText('/S0[1-9]E\\d+/');
});
