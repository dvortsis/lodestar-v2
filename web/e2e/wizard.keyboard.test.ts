// The first-run wizard (S-wizard, part 1) at /welcome against the OpenAPI mock: the whole path by
// keyboard alone, with axe on each step, Skip sending nothing, a save and a reload that resumes.
import { SettingsBackend } from '../src/lib/features/settings/form/testing/e2e-backend';
import {
	WIZARD_INDEX,
	lockedUpdates,
	wizardValues
} from '../src/lib/features/wizard/testing/fixtures';
import {
	applied,
	finished,
	strengthening,
	weakening
} from '../src/lib/features/filters/flows/testing/fixtures';
import { expectNoA11yViolations } from './a11y';
import { expect as baseExpect, test } from './support/test';

const expect = baseExpect.configure({ timeout: 10_000 });
const h2 = (page: import('@playwright/test').Page, name: string) =>
	page.getByRole('heading', { level: 2, name });

const PACKS = ['malware', 'lures', 'fakes', 'spam', 'scams'];
const packs = new Map<string, boolean>();
const applyBodies: unknown[] = [];

test.describe('first-run wizard', () => {
	let backend: SettingsBackend;
	test.beforeEach(async ({ mock }) => {
		backend = new SettingsBackend(WIZARD_INDEX, wizardValues()).attach(mock);
		mock.on('getAuthStatus', { logged_in: true, notice_required: false, setup_required: false });
		// The download step asks which companions this build can install; none here (CMP-9c).
		mock.on('listCompanions', { companions: [] });
		// The filters API the pack step drives: packs start on, as on a fresh data directory
		// (RP-DEF); turning one off previews as weakening and applies only with the password.
		for (const id of PACKS) packs.set(id, true);
		applyBodies.length = 0;
		mock.on('getFilters', (() => ({
			status: 200,
			body: { packs: [...packs].map(([id, on]) => ({ id, on, rules: [] })) }
		})) as never);
		// The blocklist step: nothing connected, one catalog list.
		mock.on('getFilterSubscriptions', {
			catalog: [
				{
					about: 'Addresses seen sharing for anti-P2P outfits.',
					figures: {
						categories: [],
						floor: false,
						hashes: null,
						ipv4_public_share: 0.31,
						ipv4_share: 0.2,
						ipv6_ranges: 0,
						kind: 'ip',
						measured: true,
						name: 'BT_BlockLists'
					},
					format: 'p2p',
					key: 'bt_blocklists',
					kind: 'ip',
					name: 'BT_BlockLists',
					subscription: null,
					url: 'https://lists.example.org/bt.p2p.gz'
				}
			],
			connected: [],
			strictness: {
				categories: [],
				estimate: false,
				floor_hashes: 0,
				hashes: 0,
				ipv4_public_share: 0,
				ipv4_share: 0,
				ipv6_ranges: 0,
				ipv6_share: 0,
				level: 'none',
				lists: [],
				text: '',
				unknown: []
			}
		} as never);
		let turningOff = false;
		const offAssessment = weakening({ warning: 'Turning off Spam shows what it hid.' });
		mock.on('startFilterPreviewJob', ((r: { postDataJSON(): { change: { on: boolean } } }) => {
			turningOff = r.postDataJSON().change.on === false;
			return { status: 200, body: { job: 1 } };
		}) as never);
		mock.on('getFilterPreviewJob', (() => ({
			status: 200,
			body: finished(turningOff ? offAssessment : strengthening())
		})) as never);
		mock.on('applyFilterChange', ((r: {
			postDataJSON(): { change: { id: string; on: boolean }; password?: string };
		}) => {
			const body = r.postDataJSON();
			applyBodies.push(body);
			if (body.change.on === false && body.password !== 'correct horse')
				return {
					status: 401,
					body: { error: { code: 'bad_password', message: 'Wrong password.' } }
				};
			packs.set(body.change.id, body.change.on);
			return {
				status: 200,
				body: applied(body.change.on ? strengthening() : offAssessment)
			};
		}) as never);
	});

	test('keyboard only: every step, Skip, save, Done', async ({ page, go, kbd }) => {
		await go('/welcome');
		await expect(h2(page, 'Network check')).toBeVisible();
		await expect(page.getByText('Reachable', { exact: true }).first()).toBeVisible();
		await expectNoA11yViolations(page);

		// The page heading has focus after the auth check; Tab reaches Retest, then Continue.
		await kbd.tabTo(page.getByRole('button', { name: 'Continue' }));
		await kbd.press('Enter');
		await expect(h2(page, 'How it works')).toBeFocused();
		await expect(page.getByTestId('wizard-how-cold')).toContainText(
			'The index keeps growing over days and weeks'
		);
		await expectNoA11yViolations(page);

		await kbd.tabTo(page.getByRole('button', { name: 'Continue' }));
		await kbd.press('Enter');
		await expect(h2(page, 'Crawl intensity')).toBeFocused();
		await expect(page.getByRole('radio', { name: 'Balanced' })).toBeChecked();
		// Settings' own labels, never the raw key (X-wizard-labels-signout).
		await expect(page.getByRole('button', { name: 'Options for Crawl intensity' })).toBeVisible();
		await expect(page.getByText('Choose how much work the crawler schedules.')).toBeVisible();
		await expectNoA11yViolations(page);
		await kbd.tabTo(page.getByRole('radio', { name: 'Balanced' }));
		await kbd.press('ArrowLeft');
		await expect(page.getByRole('radio', { name: 'Low' })).toBeChecked();
		await kbd.tabTo(page.getByRole('button', { name: 'Save and continue' }));
		await kbd.press('Enter');
		await expect(h2(page, 'Storage & retention')).toBeFocused();
		expect(backend.patches).toEqual([{ crawler: { if_revision: 3, intensity: 'low' } }]);
		await expect(page.getByRole('button', { name: 'Options for Keep raw metadata' })).toBeVisible();
		await expect(page.getByText('Keep metadata archives for later use.')).toBeVisible();
		await expect(
			page.getByRole('button', { name: /Options for (archive_raw|mmap_mib)/ })
		).toHaveCount(0);
		await expectNoA11yViolations(page);

		// Skip sends nothing.
		await kbd.tabTo(page.getByRole('button', { name: 'Skip this step' }));
		await kbd.press('Enter');
		await expect(h2(page, 'Download client')).toBeFocused();
		await expect(page.getByText(/qBittorrent is the recommended/)).toBeVisible();
		await expect(page.getByRole('button', { name: 'Add a download client' })).toBeVisible();
		await expectNoA11yViolations(page);
		await kbd.tabTo(page.getByRole('button', { name: 'Skip this step' }));
		await kbd.press('Enter');

		// Rule packs: all five on and checked (a fresh install); uncheck one by keyboard; Continue
		// turns it off through the weakening flow: the effect warning, then the password.
		await expect(h2(page, 'Rule packs')).toBeFocused();
		for (const id of PACKS) await expect(page.getByTestId(`wizard-pack-${id}`)).toBeChecked();
		await expectNoA11yViolations(page);
		await kbd.tabTo(page.getByTestId('wizard-pack-spam'));
		await kbd.press('Space');
		await expect(page.getByTestId('wizard-pack-spam')).not.toBeChecked();
		await kbd.tabTo(page.getByRole('button', { name: 'Save and continue' }));
		await kbd.press('Enter');
		const dialog = page.getByRole('dialog', { name: 'Turn off Spam' });
		await expect(dialog.getByTestId('effect-warning-text')).toContainText('shows what it hid');
		// Focus goes to the password field, as the server asks for it.
		await expect(dialog.getByTestId('change-password')).toBeFocused();
		await expectNoA11yViolations(page);
		await page.keyboard.type('correct horse');
		await kbd.press('Enter');
		await expect(dialog.getByTestId('change-cancel')).toHaveText('Close');
		await kbd.tabTo(dialog.getByTestId('change-cancel'));
		await kbd.press('Enter');
		// Blocklists: off by default, nothing pre-checked; Skip sends nothing.
		await expect(h2(page, 'Blocklists')).toBeFocused();
		await expect(page.getByTestId('wizard-blocklist-bt_blocklists')).not.toBeChecked();
		await expectNoA11yViolations(page);
		await kbd.tabTo(page.getByRole('button', { name: 'Skip this step' }));
		await kbd.press('Enter');
		await expect(h2(page, 'Updates')).toBeFocused();
		expect(applyBodies).toEqual([
			{ change: { op: 'pack_switch', id: 'spam', on: false }, password: 'correct horse' }
		]);
		expect([...packs].filter(([, on]) => !on).map(([id]) => id)).toEqual(['spam']);
		expect(backend.patches).toHaveLength(1);
		await expect(page.getByRole('radio', { name: 'Off' })).toBeChecked();
		await expect(page.getByTestId('wizard-updates-github')).toContainText('GitHub');
		await expectNoA11yViolations(page);

		await kbd.tabTo(page.getByRole('radio', { name: 'Off' }));
		await kbd.press('ArrowDown');
		await expect(page.getByRole('radio', { name: 'Check and notify' })).toBeChecked();
		await kbd.tabTo(page.getByRole('button', { name: 'Save and continue' }));
		await kbd.press('Enter');
		await expect(h2(page, 'Done')).toBeFocused();
		await expect(page.getByTestId('wizard-place')).toHaveText('Step 12 of 12 · Done');
		expect(backend.patches.at(-1)).toEqual({ updates: { if_revision: 1, mode: 'notify' } });
		await expect(
			page.getByTestId('wizard-skipped').getByRole('link', { name: 'Storage & retention' })
		).toBeVisible();
		await expectNoA11yViolations(page);
		await kbd.tabTo(page.getByRole('link', { name: 'Go to Search' }));
		await kbd.press('Enter');
		await expect(page).toHaveURL(/\/search(?:\?|$)/);
	});

	test('a reload resumes the step; nothing is saved by moving around', async ({ page, go }) => {
		await go('/welcome');
		await page.getByRole('button', { name: 'Continue' }).click();
		await page.getByRole('button', { name: 'Continue' }).click();
		await expect(h2(page, 'Crawl intensity')).toBeVisible();
		await page.reload();
		await expect(h2(page, 'Crawl intensity')).toBeVisible();
		await page.getByRole('button', { name: 'Back' }).click();
		await expect(h2(page, 'How it works')).toBeVisible();
		expect(backend.patches).toEqual([]);
	});

	test('a value set by the environment is shown locked', async ({ page, go }) => {
		backend.change('updates', { mode: lockedUpdates() });
		await go('/welcome');
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await page.getByRole('button', { name: 'Continue' }).click();
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await expect(h2(page, 'Updates')).toBeVisible();
		await expect(page.getByRole('radio', { name: 'Check and notify' })).toBeChecked();
		await expect(page.getByRole('radio', { name: 'Check and notify' })).toBeDisabled();
		await expect(page.getByTestId('wizard-updates-locked')).toContainText('LODESTAR_UPDATES');
		await expectNoA11yViolations(page);
	});

	test('layout holds at 390 px', async ({ page, go }) => {
		await page.setViewportSize({ width: 390, height: 844 });
		await go('/welcome');
		await expect(h2(page, 'Network check')).toBeVisible();
		const overflow = await page.evaluate(
			() => document.documentElement.scrollWidth - document.documentElement.clientWidth
		);
		expect(overflow).toBeLessThanOrEqual(0);
		// The marks take about two lines on a phone; every step keeps its name and status for a
		// screen reader.
		const list = page.getByTestId('wizard-progress');
		expect((await list.boundingBox())!.height).toBeLessThan(110);
		await expect(page.getByTestId('wizard-step-network')).toContainText('4. Network check');
		await expect(page.getByTestId('wizard-step-how')).toContainText('5. How it works · Not yet');
		// The name is visually hidden (1 px box), not just off screen.
		expect(
			(await page.getByTestId('wizard-step-how').locator('span span').boundingBox())!.width
		).toBeLessThanOrEqual(1);
		expect((await page.getByTestId('wizard-step-how').boundingBox())!.width).toBeLessThan(60);
		await expectNoA11yViolations(page);
	});

	test('one line says where you are, over one row of marks, at every width', async ({
		page,
		go
	}) => {
		await go('/welcome');
		await expect(h2(page, 'Network check')).toBeVisible();
		const place = page.getByTestId('wizard-place');
		const list = page.getByTestId('wizard-progress');
		const name = page.getByTestId('wizard-step-how').locator('span span');
		for (const width of [640, 1366, 2560]) {
			await page.setViewportSize({ width, height: 800 });
			await expect(place).toHaveText('Step 4 of 12 · Network check');
			// The marks are in one row, and their names are for screen readers only.
			await expect
				.poll(async () => (await list.boundingBox())!.height, { timeout: 10_000 })
				.toBeLessThan(32);
			expect((await name.boundingBox())!.width, `${width} px`).toBeLessThanOrEqual(1);
			await expect(page.getByTestId('wizard-step-how')).toContainText('5. How it works · Not yet');
		}
		await page.getByRole('button', { name: 'Skip this step' }).click();
		await expect(place).toHaveText('Step 5 of 12 · How it works');
	});

	test('stepper: icons differ in shape and pass 3:1, names carry number and status, the line fits at 320 px', async ({
		page,
		go
	}) => {
		await page.setViewportSize({ width: 320, height: 700 });
		// Resume on Storage & retention (the longest step name), with Network done and How it works skipped.
		await page.addInitScript(() =>
			sessionStorage.setItem(
				'lodestar.wizard',
				JSON.stringify({ step: 'storage', skipped: ['how'], done: ['network'], restart: false })
			)
		);
		await go('/welcome');
		await expect(h2(page, 'Storage & retention')).toBeVisible();
		const m = await page.evaluate(() => {
			const lum = (c: string) => {
				const v = c
					.match(/[\d.]+/g)!
					.slice(0, 3)
					.map(Number);
				const f = (x: number) => ((x /= 255) <= 0.03928 ? x / 12.92 : ((x + 0.055) / 1.055) ** 2.4);
				return 0.2126 * f(v[0]!) + 0.7152 * f(v[1]!) + 0.0722 * f(v[2]!);
			};
			const bgOf = (el: Element | null): string => {
				while (el) {
					const b = getComputedStyle(el).backgroundColor;
					if (!/rgba\(.*, 0\)|transparent/.test(b)) return b;
					el = el.parentElement;
				}
				return 'rgb(255, 255, 255)';
			};
			const lis = [...document.querySelectorAll('[data-testid="wizard-progress"] li')];
			const state = (st: string) => lis.find((li) => li.getAttribute('data-state') === st)!;
			const icon = (st: string) => state(st).querySelector('svg')!;
			const ratio = (st: string) => {
				const svg = icon(st);
				const [a, b] = [lum(getComputedStyle(svg).color), lum(bgOf(svg))].sort((x, y) => y - x);
				return (a! + 0.05) / (b! + 0.05);
			};
			const place = document.querySelector<HTMLElement>('[data-testid="wizard-place"]')!;
			return {
				shapes: ['done', 'current', 'later', 'skipped'].map((st) => icon(st).innerHTML),
				ratios: ['done', 'current', 'later', 'skipped'].map(ratio),
				names: lis.map((li) => li.textContent!.replace(/\s+/g, ' ').trim()),
				placeFits:
					place.scrollWidth <= place.clientWidth && place.getBoundingClientRect().right <= 320,
				placeLines: Math.round(
					place.getBoundingClientRect().height / parseFloat(getComputedStyle(place).lineHeight)
				),
				page: document.documentElement.scrollWidth - document.documentElement.clientWidth
			};
		});
		// (a) four icons, four shapes; each at least 3:1 against its background.
		expect(new Set(m.shapes).size).toBe(4);
		for (const r of m.ratios) expect(r).toBeGreaterThanOrEqual(3);
		// (b) every item's name carries its number, its name and its status.
		expect(m.names[3]).toBe('4. Network check · Done');
		expect(m.names[4]).toBe('5. How it works · Skipped');
		expect(m.names[5]).toBe('6. Crawl intensity · Done'); // before the current step
		expect(m.names[7]).toBe('8. Download client · Not yet');
		expect(m.names).toHaveLength(12);
		// (d) the line names the current step and isn't cut at 320 px.
		await expect(page.getByTestId('wizard-place')).toHaveText('Step 7 of 12 · Storage & retention');
		await expect(page.getByTestId('wizard-step-storage')).toContainText(
			'7. Storage & retention · Current step'
		);
		expect(m.placeFits).toBe(true);
		expect(m.placeLines).toBe(1);
		expect(m.page).toBeLessThanOrEqual(0);
	});
});
