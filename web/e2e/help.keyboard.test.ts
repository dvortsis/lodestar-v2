// X-help, keyboard only (§10.13): a screen's Help link is reachable by Tab and opens its topic
// with Enter, and a topic's way back to /help is reachable too.
import { expect, test } from './support/test';

test('the Help link on Alerts is reachable by Tab and Enter opens its topic', async ({
	page,
	go,
	kbd
}) => {
	await go('/alerts');
	const link = page.getByRole('main').getByRole('link', { name: 'Help', exact: true });
	await kbd.tabTo(link);
	await expect(link).toBeFocused();
	await kbd.press('Enter');
	await expect(page).toHaveURL(/\/help\/alerts$/);
	const back = page.getByRole('link', { name: 'All help topics' });
	await kbd.tabTo(back);
	await kbd.press('Enter');
	await expect(page).toHaveURL(/\/help(\?|$)/);
	expect(await kbd.pointerEvents()).toEqual([]);
});

test('a term’s "What’s this?" opens with Enter, closes with Esc and gives focus back', async ({
	page,
	go,
	kbd
}) => {
	await go('/help/search');
	const button = page.getByTestId('term-help-estimate');
	await kbd.tabTo(button);
	await expect(button).toBeFocused();
	await expect(button).toHaveAttribute('aria-expanded', 'false');
	await kbd.press('Enter');
	await expect(button).toHaveAttribute('aria-expanded', 'true');
	await expect(page.getByTestId('term-help-text')).toContainText('estimate');
	await kbd.press('Escape');
	await expect(page.getByTestId('term-help-text')).toHaveCount(0);
	await expect(button).toBeFocused();
	await expect(button).toHaveAttribute('aria-expanded', 'false');
	expect(await kbd.pointerEvents()).toEqual([]);
});
