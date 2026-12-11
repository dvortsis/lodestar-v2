// X-first-run: the first-run guidance from the UI review of 2026-11-13, at a phone width and a
// desktop one, against the OpenAPI mock: where to find the setup token is open from the start (U2);
// the Network step leads with safety and keeps port forwarding behind "I know what port forwarding
// means" (U4); Done says what happens next and links the import guide (U6, U7). axe on each, and
// nothing scrolls sideways (the setup token commands are long).
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });

const signedIn = { logged_in: true, notice_required: false, setup_required: false };
const UNREACHABLE = {
	checked_at: 0,
	mapping: 'unavailable',
	window_s: 600,
	window_started_at: 1,
	min_window_s: 60,
	external: { ip: '203.0.113.9', port: 6881 },
	inbound_queries: 3,
	measured_s: 300,
	reachable: false,
	reason: 'no_unsolicited_queries',
	unsolicited_queries: 0,
	unsolicited_sources: 0
};

type Page = import('@playwright/test').Page;
const sideScroll = (page: Page) =>
	page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
const resumeAt = (page: Page, step: string) =>
	page.addInitScript((s) => sessionStorage.setItem('lodestar.wizard', JSON.stringify(s)), {
		step,
		skipped: [],
		done: [],
		restart: false
	});

for (const width of [320, 1280]) {
	test.describe(`at ${width} px`, () => {
		test.beforeEach(async ({ page }) => {
			await page.setViewportSize({ width, height: 900 });
		});

		test('setup: where to find the token is open from the start, and every command fits', async ({
			page,
			go,
			mock
		}) => {
			mock.on('getAuthStatus', { logged_in: false, notice_required: false, setup_required: true });
			await go('/setup');
			await page.getByLabel('I have read the Legal Notice').check();
			await page.getByRole('button', { name: 'Continue' }).click();
			await expect(page.getByLabel('Setup token')).toBeFocused();
			const where = page.getByTestId('setup-token-where');
			await expect(where).toHaveAttribute('open', '');
			for (const command of [
				'docker logs lodestar',
				'docker compose logs lodestar',
				"sudo journalctl -u lodestar --no-pager | grep 'setup token' | tail -n 1"
			])
				await expect(where.getByText(command, { exact: true })).toBeVisible();
			await expect(where.getByText(/^Get-Content -LiteralPath/)).toBeVisible();
			await expect(where.getByText(/Unraid: on the Docker tab/)).toBeVisible();
			expect(await sideScroll(page)).toBeLessThanOrEqual(0);
			// The help sits between the field and Continue; Continue is still on the page.
			await expect(page.getByRole('button', { name: 'Continue' })).toBeVisible();
			await expectNoA11yViolations(page);
		});

		test('network step: safety first, forwarding behind a closed disclosure', async ({
			page,
			go,
			mock
		}) => {
			mock.on('getAuthStatus', signedIn);
			mock.on('getNetworkCheck', UNREACHABLE as never);
			await resumeAt(page, 'network');
			await go('/welcome');
			const lead = page.getByTestId('wizard-net-lead');
			await expect(lead).toHaveText(/^Lodestar works either way\./);
			const see = page.getByTestId('wizard-net-see');
			await expect(see).toContainText('a VPN is the safe choice');
			const guide = see.getByRole('link', { name: /How to use a VPN/ });
			await expect(guide).toHaveAttribute('target', '_blank');
			// Reading order: the headline, what others see, then the check and its buttons.
			const y = async (l: import('@playwright/test').Locator) => (await l.boundingBox())!.y;
			const retest = page.getByRole('button', { name: 'Retest' });
			await expect(retest).toBeVisible();
			expect(await y(lead)).toBeLessThan(await y(see));
			expect(await y(see)).toBeLessThan(await y(retest));
			await expect(
				page.getByRole('heading', { level: 3, name: 'If it stays unreachable' })
			).toBeVisible();
			const forward = page.getByTestId('wizard-net-forward');
			await expect(forward).not.toHaveAttribute('open', '');
			await expect(forward.getByText(/forward the DHT port/)).toBeHidden();
			await forward.getByText('I know what port forwarding means').click();
			await expect(forward.getByText(/forward the DHT port/)).toBeVisible();
			await expect(forward).toContainText('Never forward port 8090');
			expect(await sideScroll(page)).toBeLessThanOrEqual(0);
			await expectNoA11yViolations(page);
		});

		test('done: what happens next, with live counts and the import guide', async ({
			page,
			go,
			mock
		}) => {
			mock.on('getAuthStatus', signedIn);
			await resumeAt(page, 'done');
			await go('/welcome');
			const next = page.getByRole('region', { name: 'What happens next' });
			await expect(next).toBeVisible();
			await expect(next.getByRole('listitem')).toHaveText([
				/^Now: /,
				/^In the first hour: /,
				/^Over the first days: /
			]);
			const link = next.getByRole('link', { name: /Read the import guide/ });
			await expect(link).toHaveAttribute(
				'href',
				'https://github.com/dvortsis/lodestar-v2/blob/main/docs/operations.md#importing-from-magnetico-or-bitmagnet'
			);
			await expect(link).toHaveAttribute('rel', 'noopener noreferrer');
			await expect(page.getByTestId('wizard-live')).toBeVisible();
			expect(await sideScroll(page)).toBeLessThanOrEqual(0);
			await expectNoA11yViolations(page);
		});
	});
}
