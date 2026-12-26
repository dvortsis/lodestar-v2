// The restart banner and flow (§10.10.6) against the OpenAPI mock: the pending banner, the
// confirmation, the full-page Restarting state that polls /healthz, and the two-minute give-up.
// No fixed sleeps: every wait is a condition with a deadline, and the give-up runs on the test
// clock.
import type { Locator, Page } from '@playwright/test';
import { expectNoA11yViolations } from './a11y';
import { SettingsBackend } from '../src/lib/features/settings/form/testing/e2e-backend';
import { mockAllSettings } from './support/settings-screens';
import { expect, test } from './support/test';
import { enlarge } from './support/text-size';
import type { OpenApiMock } from './mock/openapi-mock';

const DEADLINE = { timeout: 15_000 };

type Json = Record<string, unknown>;

/** `GET /system` as the mock's documented example, with the restart facts this spec varies. */
function systemWith(mock: OpenApiMock, over: Json): Json {
	const example = mock.operations.find((o) => o.id === 'getSystem')?.example?.body as Json;
	return { ...example, ...over };
}

/**
 * The chrome starts the restart watch (and with it the banner) on the first interaction, or 30 s
 * after load. A key press is the interaction; it is repeated until the page has hydrated and taken
 * it, then the banner is waited for.
 */
const engage = (page: Page) =>
	expect(async () => {
		await page.keyboard.press('Shift');
		await expect(page.getByTestId('restart-count')).toBeVisible({ timeout: 1_000 });
	}).toPass({ timeout: 15_000 });

/** The Settings screens whose form has a save bar; the others save each change at once. */
const SAVE_BAR = [
	'crawler',
	'import',
	'insights',
	'integrations',
	'notifications',
	'search',
	'storage',
	'trackers'
];

/** A field this screen can change, and a change to it. */
const EDITABLE =
	'input[type="checkbox"]:enabled, input[type="radio"]:enabled:not(:checked), [role="switch"]:enabled, input[type="number"]:enabled:not([readonly]), input[type="text"]:enabled:not([readonly]), input:not([type]):enabled:not([readonly])';
const edit = async (field: Locator) => {
	const type = await field.getAttribute('type');
	if (type === 'checkbox' || type === 'radio' || (await field.getAttribute('role')) === 'switch')
		await field.click({ force: true });
	else await field.fill('17');
};

const pending = { restart_required: ['network.dht_port', 'crawler.timeout_secs'] };

async function openRestartConfirmation(page: Page) {
	await engage(page);
	await expect(page.getByTestId('restart-count')).toHaveText(
		/2 changes apply after a restart/,
		DEADLINE
	);
	await page.getByRole('button', { name: 'Restart now' }).click();
	await expect(page.getByRole('dialog', { name: 'Restart Lodestar?' })).toBeVisible();
	await expect(page.getByTestId('restart-warning')).toContainText(
		/Crawling pauses for about \d+ seconds/
	);
}

test.describe('restart banner', () => {
	test('shows the pending changes, with a button only when the server can restart', async ({
		page,
		go,
		mock
	}) => {
		mock.on(
			'getSystem',
			systemWith(mock, {
				...pending,
				restart: {
					available: false,
					estimated_seconds: 4,
					hint: 'Restart the container',
					method: 'manual'
				}
			}) as never
		);
		await go('/settings');
		await engage(page);
		await expect(page.getByTestId('restart-count')).toBeVisible(DEADLINE);
		await expect(page.getByTestId('restart-hint')).toContainText('Restart the container');
		await expect(page.getByRole('button', { name: 'Restart now' })).toHaveCount(0);
		await expectNoA11yViolations(page);
	});

	test('restart now: confirm, wait for /healthz, reload with nothing pending', async ({
		page,
		go,
		mock
	}) => {
		let restarted = false;
		let healthChecks = 0;
		mock.on('getSystem', (() =>
			restarted
				? systemWith(mock, { restart_required: [], started_at: 2_000 })
				: systemWith(mock, { ...pending, started_at: 1_000 })) as never);
		mock.on('restartSystem', (() => {
			restarted = true;
			return { status: 202, body: { estimated_seconds: 4, restarting: true } };
		}) as never);
		// Down for the first two probes, then back: the page must wait for it.
		await page.route('**/healthz', (route) =>
			++healthChecks <= 2 && restarted ? route.abort() : route.fulfill({ status: 200, body: 'ok' })
		);
		await go('/settings');
		await openRestartConfirmation(page);
		await expectNoA11yViolations(page);
		await page.getByRole('dialog').getByRole('button', { name: 'Restart now' }).click();
		await expect(page.getByTestId('restarting-page')).toBeVisible();
		await expect(page.getByTestId('restarting-status')).toContainText('restarting');
		await expectNoA11yViolations(page);
		// Back: the page reloads onto Settings with no banner.
		await expect(page.getByTestId('restarting-page')).toHaveCount(0, DEADLINE);
		await expect(page.getByRole('heading', { name: 'Needs attention' })).toBeVisible(DEADLINE);
		await expect(page.getByTestId('restart-banner')).toHaveCount(0);
	});

	test('a 409 shows the server message and stops', async ({ page, go, mock }) => {
		mock.on('getSystem', systemWith(mock, pending) as never);
		mock.error('restartSystem', 409, 'restart_failed', 'It could not get ready to restart.');
		await go('/settings');
		await openRestartConfirmation(page);
		await page.getByRole('dialog').getByRole('button', { name: 'Restart now' }).click();
		await expect(page.getByTestId('restart-failure')).toHaveText(
			'It could not get ready to restart.'
		);
		await expect(page.getByTestId('restarting-page')).toHaveCount(0);
	});

	test('not back within two minutes: says what to check', async ({ page, go, mock }) => {
		test.setTimeout(60_000);
		await page.clock.install();
		mock.on('getSystem', systemWith(mock, pending) as never);
		mock.on('restartSystem', {
			status: 202,
			body: { estimated_seconds: 4, restarting: true }
		} as never);
		await page.route('**/healthz', (route) => route.abort());
		await go('/settings');
		await openRestartConfirmation(page);
		await page.getByRole('dialog').getByRole('button', { name: 'Restart now' }).click();
		await expect(page.getByTestId('restarting-page')).toBeVisible();
		// The test clock moves the page's timers; each step lets the next probe run.
		await expect
			.poll(
				async () => {
					await page.clock.runFor(15_000);
					return page.getByTestId('restarting-page').getAttribute('data-phase');
				},
				{ timeout: 30_000 }
			)
			.toBe('timeout');
		await expect(page.getByTestId('restarting-checks')).toContainText('lodestar healthcheck');
		await expect(page.getByRole('button', { name: 'Keep waiting' })).toBeVisible();
	});

	test('keyboard only: Restart now opens the dialog on Cancel, Escape closes the dialog', async ({
		page,
		go,
		mock
	}) => {
		mock.on('getSystem', systemWith(mock, pending) as never);
		await go('/settings');
		await engage(page);
		await expect(page.getByTestId('restart-count')).toBeVisible(DEADLINE);
		await page.getByRole('button', { name: 'Restart now' }).focus();
		await page.keyboard.press('Enter');
		const dialog = page.getByRole('dialog', { name: 'Restart Lodestar?' });
		await expect(dialog).toBeVisible();
		await expect(dialog.getByRole('button', { name: 'Cancel', exact: true })).toBeFocused();
		await page.keyboard.press('Escape');
		await expect(dialog).toHaveCount(0);
		await expect(page.getByRole('button', { name: 'Restart now' })).toBeFocused();
	});

	test('the banner floats: it does not move the heading when it appears after load', async ({
		page,
		go,
		mock
	}) => {
		let waiting = false;
		mock.on('getSystem', (() =>
			systemWith(mock, waiting ? pending : { restart_required: [] })) as never);
		await go('/settings');
		const heading = page.getByRole('heading', { name: 'Needs attention' });
		await expect(heading).toBeVisible(DEADLINE);
		const before = await heading.boundingBox();
		waiting = true;
		// The watch starts on the first interaction and asks again when the tab is focused.
		await expect(async () => {
			await page.keyboard.press('Shift');
			await page.evaluate(() => window.dispatchEvent(new Event('focus')));
			await expect(page.getByTestId('restart-count')).toBeVisible({ timeout: 1_000 });
		}).toPass({ timeout: 15_000 });
		const after = await heading.boundingBox();
		expect(after?.y).toBe(before?.y);
		expect(after?.x).toBe(before?.x);
		await expect(page.getByTestId('restart-announce')).toHaveText(
			/2 changes apply after a restart/
		);
	});

	test('Keep this address? shows through the watch, with nothing pending a restart', async ({
		page,
		go,
		mock
	}) => {
		let kept = false;
		mock.on('getSystem', (() =>
			systemWith(mock, {
				restart_required: [],
				address_change: kept
					? null
					: {
							deadline: Math.floor(Date.now() / 1000) + 300,
							kind: 'http_bind',
							previous_url: 'http://192.168.1.5:8090/',
							state: 'awaiting_confirmation',
							stored: true,
							url: 'http://192.168.1.5:9000/'
						}
			})) as never);
		mock.on('keepAddress', (() => {
			kept = true;
			return { address_change: null, restarting: false };
		}) as never);
		await go('/settings');
		const keep = page.getByRole('button', { name: 'Keep this address' });
		await expect(async () => {
			await page.keyboard.press('Shift');
			await expect(keep).toBeVisible({ timeout: 1_000 });
		}).toPass({ timeout: 15_000 });
		await expect(page.getByTestId('keep-countdown')).toContainText(/\d:\d\d/);
		await keep.click();
		await expect.poll(() => mock.calls('keepAddress').length, DEADLINE).toBe(1);
		await expect(keep).toHaveCount(0, DEADLINE);
	});

	for (const width of [1366, 390]) {
		test(`the tray leaves the Save button reachable at ${width} px`, async ({ page, go, mock }) => {
			const backend = new SettingsBackend().attach(mock);
			mock.on('getSystem', systemWith(mock, pending) as never);
			await page.setViewportSize({ width, height: 800 });
			await go('/settings/crawler');
			const radio = page.getByRole('radio', { name: 'aggressive' });
			await expect(radio).toBeVisible(DEADLINE);
			await engage(page);
			await radio.check();
			const save = page.getByRole('button', { name: 'Save changes' });
			await expect(save).toBeVisible();
			const box = await save.boundingBox();
			expect(box).not.toBeNull();
			// What is on top at Save's centre is Save itself, not the tray.
			const top = await page.evaluate(
				({ x, y }) => document.elementFromPoint(x, y)?.closest('button')?.textContent?.trim(),
				{ x: box!.x + box!.width / 2, y: box!.y + box!.height / 2 }
			);
			expect(top).toBe('Save changes');
			await page.mouse.click(box!.x + box!.width / 2, box!.y + box!.height / 2);
			await expect.poll(() => backend.patches.length, DEADLINE).toBe(1);
		});
	}

	for (const dirty of [false, true]) {
		test(`the page makes room for the tray: the last control is reachable at 390 px (${dirty ? 'with' : 'without'} unsaved edits)`, async ({
			page,
			go,
			mock
		}) => {
			new SettingsBackend().attach(mock);
			mock.on('getSystem', systemWith(mock, pending) as never);
			await page.setViewportSize({ width: 390, height: 800 });
			await go('/settings/crawler');
			const radio = page.getByRole('radio', { name: 'aggressive' });
			await expect(radio).toBeVisible(DEADLINE);
			await engage(page);
			if (dirty) await radio.check();
			await expect(page.getByTestId('restart-tray')).toBeVisible();
			// To the very end of the page, where nothing may sit under the tray.
			await page.evaluate(() => window.scrollTo(0, document.documentElement.scrollHeight));
			// No control's box, not just its centre, overlaps the tray's.
			const covered = await page.evaluate(() => {
				const tray = document
					.querySelector('[data-testid="restart-tray"]')!
					.getBoundingClientRect();
				const controls = [
					...document.querySelectorAll<HTMLElement>(
						'main input, main button, main [role="switch"], main [role="radio"]'
					)
				].filter((el) => el.checkVisibility() && el.getBoundingClientRect().height > 0);
				return controls.flatMap((el) => {
					const r = el.getBoundingClientRect();
					const overlaps =
						r.bottom > tray.top &&
						r.top < tray.bottom &&
						r.right > tray.left &&
						r.left < tray.right;
					return overlaps ? [`${el.tagName} ${el.textContent?.trim().slice(0, 30)}`] : [];
				});
			});
			expect(covered).toEqual([]);
		});
	}

	// The bar comes to rest at its form's end, so a short screen has it far up the page.
	for (const id of SAVE_BAR)
		for (const text of [1, 2])
			test(`the tray and the save bar of ${id} never cover each other, ${text * 100}% text`, async ({
				page,
				go,
				mock
			}) => {
				mockAllSettings(mock);
				mock.on('getSystem', systemWith(mock, pending) as never);
				if (text > 1) await enlarge(page, text);
				await go(`/settings/${id}`);
				await engage(page);
				// On Notifications the first fields save with buttons of their own.
				const kind = id === 'notifications' ? 'input:not([type])' : EDITABLE;
				await edit(page.locator('main .ls-field').locator(kind).first());
				await expect(page.getByTestId('save-bar')).toBeVisible(DEADLINE);
				const over = () =>
					page.evaluate(() => {
						const [a, b] = ['restart-tray', 'save-bar'].map((t) =>
							document.querySelector(`[data-testid="${t}"]`)!.getBoundingClientRect()
						) as [DOMRect, DOMRect];
						return a.top < b.bottom && b.top < a.bottom && a.left < b.right && b.left < a.right;
					});
				for (const width of [320, 390, 768, 1366]) {
					await page.setViewportSize({ width, height: 800 });
					for (const share of [0, 0.25, 0.5, 0.75, 1]) {
						await page.evaluate(
							(s) => scrollTo(0, s * (document.documentElement.scrollHeight - innerHeight)),
							share
						);
						await expect
							.poll(over, { ...DEADLINE, message: `${width} px, scrolled ${share * 100}%` })
							.toBe(false);
					}
				}
			});
});
