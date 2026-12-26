// What a part that can't load leaves on the page (src/lib/ui/part), and a way to fail one.
import { expect as base, type Page } from '@playwright/test';
import { chunk } from './chunk';

const expect = base.configure({ timeout: 10_000 });

export const TEXT = "This part of the page couldn't load. Reload the page and try again.";
/** The line in a part's place. */
export const line = (page: Page) => page.getByTestId('part-missing');
/** The message for a press. */
export const toast = (page: Page, text = TEXT) =>
	page.getByTestId('toast').filter({ hasText: text });

/** Fails `modules`' chunks, runs `check`, and expects no uncaught error by the end of it. */
export async function without(page: Page, modules: string[], check: () => Promise<void>) {
	const errors: string[] = [];
	page.on('pageerror', (error) => errors.push(error.message));
	const gates = await Promise.all(modules.map((m) => chunk(page, `src/lib/${m}`)));
	for (const gate of gates) gate.mode = 'fail';
	await check();
	for (const [i, gate] of gates.entries())
		await expect.poll(() => gate.asked, modules[i]).toBeGreaterThan(0);
	// What failed has reached the page: a request made after it has been answered.
	await page.evaluate(() => fetch('/robots.txt').then(() => new Promise((r) => setTimeout(r))));
	expect(errors).toEqual([]);
}
