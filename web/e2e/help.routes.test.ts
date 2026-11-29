// X-help: the in-app help (§10.14.1) against the OpenAPI mock. /help lists the topics and the
// terms and filters both, a topic reads as plain text, "Something's wrong" says what to check,
// where the logs are and how to report, an unknown topic is a 404, a screen's Help link opens its
// topic, and axe is clean in Riverstone light and dark. Nothing outside the app is fetched.
import { expectNoA11yViolations } from './a11y';
import { interact } from './support/interact';
import { expect, test } from './support/test';

for (const mode of ['light', 'dark'] as const) {
	test.describe(`Riverstone ${mode}`, () => {
		test.use({ themeId: `riverstone-${mode}`, colorMode: mode });

		test('/help lists the topics and the terms, and the search box filters both', async ({
			page,
			go
		}) => {
			await go('/help');
			await expect(page.getByRole('heading', { level: 1, name: 'Help' })).toBeVisible();
			await expect(page.getByTestId('help-topic-search')).toHaveAttribute('href', '/help/search');
			await expect(page.getByTestId('help-topic-problem')).toBeVisible();
			await expect(page.locator('#term-estimate')).toContainText('estimate');
			await expectNoA11yViolations(page);

			await page.getByRole('searchbox', { name: 'Search help' }).fill('junk');
			await expect(page.getByTestId('help-topic-discover')).toHaveCount(0);
			await expect(page.locator('#term-junk')).toBeVisible();
			await page.getByRole('searchbox', { name: 'Search help' }).fill('zzzz no such thing');
			await expect(page.getByTestId('help-none')).toBeVisible();
		});

		test('"Something\'s wrong" says what to check, where the logs are and how to report', async ({
			page,
			go
		}) => {
			await go('/help/problem');
			await expect(
				page.getByRole('heading', { level: 1, name: "Something's wrong" })
			).toBeVisible();
			await expect(
				page.getByRole('heading', { level: 2, name: 'Where the logs are' })
			).toBeVisible();
			await expect(
				page.getByRole('heading', { level: 2, name: 'How to report a problem' })
			).toBeVisible();
			await expect(page.getByTestId('help-items').locator('li')).toHaveCount(5);
			await expectNoA11yViolations(page);
		});
	});
}

test('links into the full guide open in a new tab and nothing is fetched until followed', async ({
	page,
	go
}) => {
	const outside: string[] = [];
	page.on('request', (r) => {
		if (!r.url().startsWith('http://localhost') && !r.url().startsWith('http://127.0.0.1'))
			outside.push(r.url());
	});
	await go('/help/search');
	const guide = page.getByTestId('help-guide');
	await expect(guide).toHaveAttribute('target', '_blank');
	await expect(guide).toHaveAttribute('rel', /noopener/);
	await expect(guide).toHaveAttribute(
		'href',
		/docs\/user\/05-use-lodestar\.md#51-search-and-filter$/
	);
	expect(outside).toEqual([]);
});

test('an unknown topic is the not-found page', async ({ page, go }) => {
	await go('/help/no-such-topic');
	await expect(page.getByTestId('state-screen')).toBeVisible();
	await expect(page.getByRole('heading', { level: 1, name: 'Page not found' })).toBeVisible();
});

test('a screen’s Help link opens its topic', async ({ page, go }) => {
	await go('/alerts');
	await page.getByRole('main').getByRole('link', { name: 'Help', exact: true }).click();
	await expect(page).toHaveURL(/\/help\/alerts$/);
	await expect(page.getByRole('heading', { level: 1, name: 'Alerts' })).toBeVisible();
});

test('the overflow menu offers Help', async ({ page, go }) => {
	await go('/search');
	await interact(page); // the full bar loads on the first interaction
	await page.getByTestId('more-button').click();
	await page.getByRole('menuitem', { name: 'Help' }).click();
	await expect(page).toHaveURL(/\/help(\?|$)/);
});
