// S-filters, keyboard only: Settings → Filters & Safety. A loosening action asks for the password
// and Cancel sends nothing; the locked floor has no control; held adult items stay out of view
// while 18+ is off. Every state is checked with axe.
import { expectNoA11yViolations } from './a11y';
import type { OpenApiMock } from './mock/openapi-mock';
import { expect, test } from './support/test';

const H = 'a'.repeat(40);
const HA = 'b'.repeat(40);
const preview = {
	quarantine: 3,
	tombstones: 17,
	stored: 120,
	removed_from_floor: 0,
	caught_30d: 214,
	core_caught_30d: 9,
	per_day: 7,
	estimate: false
};
const weakening = {
	weakening: true,
	confirm: true,
	warning: 'Turning off CS-4a stops that child-safety check for every torrent.',
	preview,
	neutralize: null
};

function serve(mock: OpenApiMock) {
	mock.on('getFilters', {
		allow: [],
		core: [
			{ id: 'CS-1a', on: true, floor: true, action: 'drop' },
			{ id: 'CS-4a', on: true, floor: false, action: 'quarantine' }
		],
		cs1_entries: 12,
		exceptions: [],
		ip_ranges: 0,
		overrides: [],
		pack_conditions: [],
		packs: [],
		packs_seeded_over_rules: null,
		pending_floor_removals: [],
		pending_pack_versions: [],
		quarantine: 2,
		rules: [],
		subscriptions: [],
		version: 4
	});
	mock.on('getFilterQueue', {
		decisions_30d: [],
		next_cursor: null,
		quarantine: [
			{
				hash: H,
				rule: 'CS-4a',
				at: 1,
				expires_at: 2,
				sealed: true,
				adult_hold: false,
				listed: true,
				pack_review: false
			},
			{
				hash: HA,
				rule: 'CS-5a',
				at: 1,
				expires_at: 2,
				sealed: true,
				adult_hold: true,
				listed: false,
				pack_review: false
			}
		]
	});
	mock.on('getSettings', {
		section: 'content',
		restart_required: [],
		revision: 1,
		fields: {
			show_adult: {
				value: false,
				env: null,
				read_only: false,
				restart_required: false,
				source: 'default'
			}
		}
	});
	mock.on('startFilterPreviewJob', { status: 202, body: { job: 1 } });
	mock.on('getFilterPreviewJob', {
		state: 'done',
		progress: { phase: 'done', done: 1, total: 1 },
		assessment: weakening
	});
	mock.on('cancelFilterPreviewJob', { ok: true });
}

test('floor has no control, adult holds stay hidden, and the screen has no axe violations', async ({
	page,
	go,
	mock
}) => {
	serve(mock);
	await go('/settings/filters');
	await expect(page.getByRole('heading', { level: 1, name: 'Filters & Safety' })).toBeVisible();
	await expect(page.getByTestId('core-switch-CS-4a')).toBeVisible();
	await expect(page.getByTestId('core-CS-1a').getByRole('button')).toHaveCount(0);
	await expect(page.getByTestId(`queue-${H}`)).toBeVisible();
	await expect(page.getByTestId(`queue-${HA}`)).toHaveCount(0);
	await expectNoA11yViolations(page);
});

test('turn off a core rule: preview, password, Esc sends nothing', async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	await go('/settings/filters');
	const invoker = page.getByTestId('core-switch-CS-4a');
	await kbd.tabTo(invoker, 40);
	await kbd.press('Enter');
	await expect(page.getByLabel('Password')).toBeFocused();
	await expectNoA11yViolations(page);
	await kbd.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	await expect(invoker).toBeFocused();
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
});

test('release a held torrent from the keyboard: the dialog asks first', async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	await go('/settings/filters');
	await kbd.tabTo(page.getByTestId(`queue-release-${H}`), 60);
	await kbd.press('Enter');
	await expect(page.getByLabel('Password')).toBeFocused();
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
	await kbd.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
});

test('confirm says what else it refuses, before anything is sent', async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	mock.on('getFilterPreviewJob', {
		state: 'done',
		progress: { phase: 'done', done: 1, total: 1 },
		assessment: {
			...weakening,
			weakening: false,
			confirm: false,
			warning: null,
			blocks_sizes: { files: 3, bytes: 9_000_000 }
		}
	});
	mock.on('getFilterSameSizes', { stored: 4 });
	await go('/settings/filters');
	await kbd.tabTo(page.getByTestId(`queue-confirm-${H}`), 60);
	await kbd.press('Enter');
	await expect(page.getByTestId('effect-warning')).toContainText('exactly these sizes');
	await expect(page.getByTestId('same-sizes-stored')).toHaveText('4');
	await expectNoA11yViolations(page);
	await kbd.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
});

test('take back a mark from the keyboard: the list, then the password', async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	mock.on('getFilterConfirmed', {
		entries: [
			{
				hashes: [H, HA],
				reported: false,
				added_at: 1_766_700_000,
				by_sizes: [{ files: 3, bytes: 9_000_000, dropped: 2, shared: true }]
			}
		],
		next_cursor: null
	});
	await go('/settings/filters');
	await kbd.tabTo(page.getByTestId('filters-mine-show'), 40);
	await kbd.press('Enter');
	const back = page.getByTestId(`mine-take-back-${H}`);
	await expect(back).toBeVisible();
	// The button that showed the list is gone: its heading has the focus.
	await expect(page.getByRole('heading', { name: 'Torrents you marked as abuse' })).toBeFocused();
	await expect(page.getByTestId('filters-mine')).toContainText('Refused so far: 2');
	await expectNoA11yViolations(page);
	await kbd.tabTo(back, 60);
	await kbd.press('Enter');
	await expect(page.getByLabel('Password')).toBeFocused();
	await expectNoA11yViolations(page);
	await kbd.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	await expect(back).toBeFocused();
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
});

test('after a mark is taken back, focus goes to the next one, then to the heading', async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	const list = (...hashes: string[]) =>
		mock.on('getFilterConfirmed', {
			entries: hashes.map((h) => ({
				hashes: [h],
				reported: false,
				added_at: 1_766_700_000,
				by_sizes: []
			})),
			next_cursor: null
		});
	const C = 'c'.repeat(40);
	list(HA, H, C);
	mock.on('applyFilterChange', { applied: true, assessment: weakening, version: 5, removed: 1 });
	await go('/settings/filters');
	await kbd.tabTo(page.getByTestId('filters-mine-show'), 40);
	await kbd.press('Enter');
	const button = (h: string) => page.getByTestId(`mine-take-back-${h}`);
	const heading = page.getByRole('heading', { name: 'Torrents you marked as abuse' });
	await kbd.tabTo(button(H), 60);
	for (const [taken, left, focused] of [
		[H, [HA, C], button(C)],
		[C, [HA], heading]
	] as const) {
		await expect(button(taken)).toBeFocused();
		await kbd.press('Enter');
		await expect(page.getByLabel('Password')).toBeFocused();
		await page.keyboard.type('pw');
		list(...left);
		await kbd.press('Enter');
		await expect(button(taken)).toHaveCount(0);
		await kbd.press('Escape');
		await expect(page.getByRole('dialog')).toHaveCount(0);
		await expect(focused).toBeFocused();
	}
});

test("what was judged on a source's listing: said in the review and before a name, and listed", async ({
	page,
	go,
	mock,
	kbd
}) => {
	serve(mock);
	mock.on('getFilterTombstones', {
		tombstones: [
			{
				hash: HA,
				rule: 'CS-3a',
				at: 1_766_700_000,
				adult_hold: false,
				listed: true,
				pack_review: false
			}
		],
		next_cursor: null,
		total: 1,
		total_adult: 0
	});
	await go('/settings/filters');
	await expect(page.getByTestId(`queue-listed-${H}`)).toBeVisible();
	const reveal = page.getByTestId(`queue-reveal-${H}`);
	await kbd.tabTo(reveal, 60);
	await kbd.press('Enter');
	await expect(page.getByLabel('Password')).toBeFocused();
	await expect(page.getByTestId('reveal-listed')).toBeVisible();
	await expectNoA11yViolations(page);
	await kbd.press('Escape');
	await expect(page.getByRole('dialog')).toHaveCount(0);
	await kbd.tabTo(page.getByTestId('listed-show'), 20);
	await kbd.press('Enter');
	await expect(page.getByTestId(`listed-${HA}`)).toBeVisible();
	await expect(page.locator('#filters-listed-h')).toBeFocused();
	await expect(page.getByTestId('listed-count')).toHaveText('1 blocked');
	await expectNoA11yViolations(page);
	expect(mock.calls('applyFilterChange')).toHaveLength(0);
});
