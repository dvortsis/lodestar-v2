// Safety invariants of the Filters & Safety screen (S-filters). The wire is a scripted fetch.
import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { cleanup, configure, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import FiltersScreen from './FiltersScreen.svelte';
import { adultOn } from './model.svelte';
import { mockFetch } from '../flows/testing/fetch';
import {
	applied,
	finished,
	preview,
	running,
	strengthening,
	weakening
} from '../flows/testing/fixtures';
import { loosensChildSafety } from '../flows/changes';

configure({ defaultHidden: true, asyncUtilTimeout: 10_000 });

const H = 'a'.repeat(40);
const HA = 'b'.repeat(40);
const overview = (over: Record<string, unknown> = {}) => ({
	allow: [{ id: 2, query: 'type:movie' }],
	core: [
		{ id: 'CS-1a', on: true, floor: true, action: 'drop' },
		{ id: 'CS-4a', on: true, floor: false, action: 'quarantine' }
	],
	cs1_entries: 12,
	exceptions: [{ id: 3, rule: 'CS-4a', hashes: [H] }],
	ip_ranges: 0,
	overrides: [
		{ id: 8, keyword: 'x', strength: 'override', scope: null, expires_at: null, shadow_until: null }
	],
	packs: [{ id: 'malware', on: true, rules: [] }],
	pending_floor_removals: [
		{ source: 'file:/a', kind: 'file', name: '/a', entries: 2, hashes: [H] }
	],
	quarantine: 2,
	rules: [
		{ id: 5, query: 'name:"x"', action: 'hide', enabled: true, shadow_until: null, unless: null }
	],
	subscriptions: [],
	version: 4,
	...over
});
const queue = {
	decisions_30d: [{ rule: 'CS-5a', action: 'quarantine', count: 37, shadow: false }],
	next_cursor: null,
	quarantine: [
		{
			hash: H,
			rule: 'CS-4a',
			at: 1,
			expires_at: 2,
			sealed: true,
			adult_hold: false,
			name: 'SECRET-NAME'
		},
		{
			hash: HA,
			rule: 'CS-5a',
			at: 1,
			expires_at: 2,
			sealed: true,
			adult_hold: true,
			name: 'SECRET-NAME'
		}
	]
};
const content = (show: boolean) => ({ revision: 1, fields: { show_adult: { value: show } } });

let net: ReturnType<typeof mockFetch>;
function setup(adult = false, over: Record<string, unknown> = {}) {
	net = mockFetch();
	net.on('GET /filters', { body: overview(over) });
	net.on('GET /filters/queue', { body: queue });
	net.on('GET /settings/content', { body: content(adult) });
	net.on('POST /filters/preview/jobs', { status: 202, body: { job: 7 } });
	net.on('POST /filters/preview/jobs/{id}/cancel', { body: { ok: true } });
	return render(FiltersScreen);
}
const job = (a: ReturnType<typeof weakening>) =>
	net.on('GET /filters/preview/jobs/{id}', { body: finished(a) });
afterEach(() => vi.unstubAllGlobals());
// The screen loads its dialogs and panels on demand. Transform them once here, not inside whichever
// test first opens one: a cold first import under a loaded CI runner took the dialog-title test past
// 5 s (X-filters-dialog-test-timeout). 15 s is the repo's >=10 s rule for one-off waits.
beforeAll(async () => {
	await Promise.all([
		import('../flows-door').then((door) => door.load()),
		import('./Queue.svelte'),
		import('./Packs.svelte'),
		import('./packs/PacksScreen.svelte'),
		import('./Marked.svelte'),
		import('./SameSizes.svelte'),
		import('./ListedDrops.svelte')
	]);
}, 15_000);
beforeEach(() => vi.useRealTimers());

describe('locked floor', () => {
	it('has no control, while a normal core rule does', async () => {
		setup();
		await screen.findByTestId('core-CS-1a');
		expect(screen.queryByTestId('core-switch-CS-1a')).toBeNull();
		expect(screen.getByTestId('core-CS-1a').querySelector('button')).toBeNull();
		expect(screen.getByTestId('core-switch-CS-4a')).toBeTruthy();
	});
	it('ignores URL parameters', async () => {
		history.replaceState(null, '', '/settings/filters?off=CS-1a&rule=CS-1a&on=0');
		setup();
		await screen.findByTestId('core-CS-1a');
		expect(net.to('/filters/apply')).toHaveLength(0);
		expect(net.to('/filters/preview')).toHaveLength(0);
		history.replaceState(null, '', '/');
	});
});

describe('rule and pack names (I5)', () => {
	it('names each core rule and pack in plain words, with the code beside it and what it checks', async () => {
		setup(false, {
			packs: [
				{ id: 'malware', on: true, rules: [] },
				{ id: 'unauthorised-copy', on: true, rules: [] }
			]
		});
		const row = await screen.findByTestId('core-CS-4a');
		expect(row.textContent).toContain('Child terms near sexual terms');
		expect(row.querySelector('code')?.textContent).toBe('CS-4a');
		expect(row.textContent).toContain('A word for a child near a sexual term');
		expect(screen.getByTestId('core-switch-CS-4a').textContent?.trim()).toBe(
			'Turn off Child terms near sexual terms'
		);
		const malware = await screen.findByTestId('pack-malware');
		expect(malware.textContent).toContain('Malware');
		expect(malware.textContent).toContain('MW-6');
		const uc = screen.getByTestId('pack-unauthorised-copy');
		expect(uc.textContent).toContain('Unauthorised copies');
		expect(uc.textContent).toContain("can't know who holds the rights");
		expect(uc.textContent).toContain('Always allow');
		// The separate "What each pack hides" door is gone: each pack says it.
		expect(screen.queryByTestId('packs-about')).toBeNull();
	});
	it('shows a code it has no words for alone, never an empty label', async () => {
		setup(false, {
			core: [{ id: 'CS-9z', on: true, floor: false, action: 'quarantine' }],
			packs: [{ id: 'later-pack', on: true, rules: [] }]
		});
		const row = await screen.findByTestId('core-CS-9z');
		expect(row.querySelector('code')?.textContent).toBe('CS-9z');
		expect(screen.queryByTestId('rule-name-CS-9z')).toBeNull();
		expect(screen.getByTestId('core-switch-CS-9z').textContent?.trim()).toBe('Turn off CS-9z');
		const pack = await screen.findByTestId('pack-later-pack');
		expect(pack.querySelector('code')?.textContent).toBe('later-pack');
		expect(screen.queryByTestId('rule-name-later-pack')).toBeNull();
	});
	it('titles the dialog with the rule’s name and says what it checks', async () => {
		setup();
		job(weakening());
		await fireEvent.click(await screen.findByTestId('core-switch-CS-4a'));
		const dialog = await screen.findByRole('dialog');
		expect(dialog.getAttribute('aria-labelledby')).toBeTruthy();
		const title = document.getElementById(dialog.getAttribute('aria-labelledby')!);
		expect(title?.textContent).toBe('Change Child terms near sexual terms');
		const described = document.getElementById(dialog.getAttribute('aria-describedby')!);
		expect(described?.textContent).toContain('A word for a child near a sexual term');
	});
});

describe('danger style for loosening child safety', () => {
	it('turning a core rule off is a danger button; turning one on and pack switches are not', async () => {
		setup(false, {
			core: [
				{ id: 'CS-1a', on: true, floor: true, action: 'drop' },
				{ id: 'CS-4a', on: true, floor: false, action: 'quarantine' },
				{ id: 'CS-2a', on: false, floor: false, action: 'quarantine' }
			]
		});
		expect((await screen.findByTestId('core-switch-CS-4a')).className).toContain('btn-error');
		expect(screen.getByTestId('core-switch-CS-2a').className).not.toContain('btn-error');
		expect((await screen.findByTestId('pack-switch-malware')).className).not.toContain('btn-error');
		expect(screen.getByTestId('pending-remove-file:/a').className).toContain('btn-error');
	});
	const apply: [string, string, boolean][] = [
		['core off', 'core-switch-CS-4a', true],
		['floor removal', 'pending-remove-file:/a', true],
		['pack off', 'pack-switch-malware', false],
		['rule disable', 'rule-toggle-5', false]
	];
	for (const [name, id, danger] of apply)
		it(`${name}: Apply is ${danger ? '' : 'not '}in the danger style, and the flow is the same`, async () => {
			setup();
			job(weakening());
			await fireEvent.click(await screen.findByTestId(id));
			await screen.findByTestId('change-password');
			const button = screen.getByTestId('change-apply');
			expect(button.className.includes('btn-error')).toBe(danger);
			expect(button.className.includes('btn-primary')).toBe(!danger);
			// Still a weakening change: the password before any apply.
			expect(net.to('/filters/apply')).toHaveLength(0);
		});
	it('Release and False positive on a child-safety hold are danger; on a pack hold and Confirm, not', async () => {
		setup();
		const PK = 'c'.repeat(40);
		net.on('GET /filters/queue', {
			body: {
				...queue,
				quarantine: [
					queue.quarantine[0],
					{ ...queue.quarantine[0], hash: PK, rule: 'MW-4', sealed: false, name: null }
				]
			}
		});
		const release = await screen.findByTestId(`queue-release-${H}`);
		expect(release.className).toContain('btn-error');
		expect(screen.getByTestId(`queue-fp-${H}`).className).toContain('btn-error');
		// Confirming abuse strengthens: the ordinary style.
		expect(screen.getByTestId(`queue-confirm-${H}`).className).not.toContain('btn-error');
		const pack = await screen.findByTestId(`queue-release-${PK}`);
		expect(pack.className).not.toContain('btn-error');
		expect(screen.getByTestId(`queue-fp-${PK}`).className).not.toContain('btn-error');
	});
	const queueApply: [string, string, boolean][] = [
		['release of a CS hold', `queue-release-${H}`, true],
		['false positive on a CS hold', `queue-fp-${H}`, true],
		['confirm', `queue-confirm-${H}`, false]
	];
	for (const [name, id, danger] of queueApply)
		it(`${name}: Apply is ${danger ? '' : 'not '}in the danger style, and the password still comes first`, async () => {
			setup();
			job(weakening());
			await fireEvent.click(await screen.findByTestId(id));
			await screen.findByTestId('change-password');
			expect(screen.getByTestId('change-apply').className.includes('btn-error')).toBe(danger);
			expect(net.to('/filters/apply')).toHaveLength(0);
		});
	it('turning a core rule back on keeps the ordinary style', async () => {
		setup(false, {
			core: [{ id: 'CS-2a', on: false, floor: false, action: 'quarantine' }]
		});
		job(strengthening());
		await fireEvent.click(await screen.findByTestId('core-switch-CS-2a'));
		const button = await screen.findByTestId('change-apply');
		expect(button.className).toContain('btn-primary');
		expect(button.textContent?.trim()).toBe('Turn on Minor age near sexual terms');
	});
});

describe('Undo takes the danger style from its assessment (X-safety-undo-danger)', () => {
	const dialogDanger = () =>
		screen.getByTestId('change-dialog').closest('[role="dialog"]')!.querySelector('.btn-error');
	const zero = { core_caught_30d: 0, removed_from_floor: 0 };
	const undoCases: [string, Parameters<typeof weakening>[0], boolean][] = [
		[
			'the server says loosens child safety',
			{ loosens_child_safety: true, preview: preview(zero) },
			true
		],
		['loosens the child-safety core', { preview: preview({ ...zero, core_caught_30d: 2 }) }, true],
		[
			'removes entries from the floor',
			{ preview: preview({ ...zero, removed_from_floor: 1 }) },
			true
		],
		['loosens only other rules', { loosens_child_safety: false, preview: preview(zero) }, false],
		['comes from a server without the flag', { preview: preview(zero) }, false]
	];
	for (const [name, over, danger] of undoCases)
		it(`an Undo that ${name}: Apply is ${danger ? '' : 'not '}in the danger style, the flow the same`, async () => {
			setup();
			job(weakening(over));
			const undo = await screen.findByTestId('filters-undo');
			// The screen's button can't know what Undo restores: always ordinary.
			expect(undo.className).not.toContain('btn-error');
			await fireEvent.click(undo);
			await screen.findByTestId('change-password');
			const button = screen.getByTestId('change-apply');
			expect(button.className.includes('btn-error')).toBe(danger);
			expect(button.className.includes('btn-primary')).toBe(!danger);
			// Not colour alone: the label names what it does, as the other loosening flows' do.
			expect(button.textContent?.trim()).toBe(danger ? 'Undo and loosen child safety' : 'Apply');
			// The same request, and the password before any apply.
			expect(JSON.parse(net.to('/filters/preview/jobs')[0]?.body ?? 'null')).toEqual({
				change: { op: 'undo' }
			});
			expect(net.to('/filters/apply')).toHaveLength(0);
		});
	it('an Undo that only strengthens keeps the ordinary style', async () => {
		setup();
		job(strengthening({ preview: preview(zero) }));
		await fireEvent.click(await screen.findByTestId('filters-undo'));
		expect((await screen.findByTestId('change-apply')).className).toContain('btn-primary');
		expect(dialogDanger()).toBeNull();
	});
	it('is ordinary while the preview runs, and after it fails', async () => {
		setup();
		net.on('GET /filters/preview/jobs/{id}', { body: running() });
		await fireEvent.click(await screen.findByTestId('filters-undo'));
		await screen.findByTestId('change-previewing');
		expect(dialogDanger()).toBeNull();
		await fireEvent.click(screen.getByTestId('change-cancel'));
		await waitFor(() => expect(screen.queryByTestId('change-dialog')).toBeNull());

		net.error('GET /filters/preview/jobs/{id}', 500, 'internal');
		await fireEvent.click(screen.getByTestId('filters-undo'));
		await screen.findByTestId('change-error');
		expect(dialogDanger()).toBeNull();
	});
	it('only Undo reads the flag: other changes keep their own style', async () => {
		setup();
		job(weakening({ loosens_child_safety: true }));
		await fireEvent.click(await screen.findByTestId('pack-switch-malware'));
		await screen.findByTestId('change-password');
		expect(screen.getByTestId('change-apply').className).toContain('btn-primary');
	});
	it('reads the flag, and the child-safety counts as support', () => {
		const a = (flag: boolean | undefined, over = {}) => ({
			loosens_child_safety: flag,
			preview: preview({ ...zero, ...over })
		});
		expect(loosensChildSafety(a(undefined))).toBe(false);
		expect(loosensChildSafety(a(false))).toBe(false);
		expect(loosensChildSafety(a(true))).toBe(true);
		expect(loosensChildSafety(a(false, { core_caught_30d: 1 }))).toBe(true);
		expect(loosensChildSafety(a(false, { removed_from_floor: 1 }))).toBe(true);
		// Other loosening counts aren't child safety.
		expect(loosensChildSafety(a(false, { caught_30d: 9, quarantine: 9 }))).toBe(false);
	});
});

describe('loosening actions and Cancel', () => {
	const cases: [string, string][] = [
		['core off', 'core-switch-CS-4a'],
		['pack off', 'pack-switch-malware'],
		['rule disable', 'rule-toggle-5'],
		['remove exception', 'exception-remove-3'],
		['remove allow', 'allow-remove-2']
	];
	for (const [name, id] of cases)
		it(`${name}: previews first, Cancel sends no apply`, async () => {
			setup();
			job(weakening());
			await fireEvent.click(await screen.findByTestId(id));
			await screen.findByTestId('change-cancel');
			expect(net.to('/filters/apply')).toHaveLength(0);
			await fireEvent.click(screen.getByTestId('change-cancel'));
			await waitFor(() => expect(screen.queryByTestId('change-dialog')).toBeNull());
			expect(net.to('/filters/apply')).toHaveLength(0);
		});
	const more: [string, string][] = [
		['release', `queue-release-${H}`],
		['false positive', `queue-fp-${H}`],
		['confirm', `queue-confirm-${H}`],
		['remove override', 'override-remove-8'],
		['remove rule', 'rule-remove-5'],
		['floor removal', 'pending-remove-file:/a'],
		['undo', 'filters-undo']
	];
	for (const [name, id] of more)
		it(`${name}: previews first, Cancel sends no apply`, async () => {
			setup(true);
			job(weakening());
			await fireEvent.click(await screen.findByTestId(id));
			await screen.findByTestId('change-password');
			expect(net.to('/filters/preview/jobs').length).toBeGreaterThan(0);
			await fireEvent.click(screen.getByTestId('change-cancel'));
			await waitFor(() => expect(screen.queryByTestId('change-dialog')).toBeNull());
			expect(net.to('/filters/apply')).toHaveLength(0);
		});
	it('add Always allow: previews first, Cancel sends no apply', async () => {
		setup();
		job(weakening());
		await screen.findByTestId('allow-add');
		await fireEvent.input(document.querySelector('input[name="allow-query"]')!, {
			target: { value: 'type:movie' }
		});
		await fireEvent.click(screen.getByTestId('allow-add'));
		await screen.findByTestId('change-password');
		await fireEvent.click(screen.getByTestId('change-cancel'));
		await waitFor(() => expect(screen.queryByTestId('change-dialog')).toBeNull());
		expect(net.to('/filters/apply')).toHaveLength(0);
	});
	it('a weakening change asks for the password before any apply', async () => {
		setup();
		job(weakening());
		await fireEvent.click(await screen.findByTestId('core-switch-CS-4a'));
		await screen.findByTestId('change-password');
		expect(net.to('/filters/apply')).toHaveLength(0);
	});
});

describe('a failed request keeps the safer state', () => {
	it('a refused turn-off leaves the rule On', async () => {
		setup();
		job(weakening());
		net.error('POST /filters/apply', 500, 'boom');
		await fireEvent.click(await screen.findByTestId('core-switch-CS-4a'));
		const pw = await screen.findByTestId('change-password');
		await fireEvent.input(pw, { target: { value: 'pw' } });
		await fireEvent.click(screen.getByTestId('change-apply'));
		await screen.findByTestId('change-retry');
		const row = screen.getByTestId('core-CS-4a');
		expect(row.textContent).toContain('On');
		expect(row.textContent).not.toContain('Off');
	});
	it('a failed reload after an apply says the screen may be out of date', async () => {
		setup();
		job(weakening());
		net.on('POST /filters/apply', { body: { applied: true, assessment: weakening(), version: 5 } });
		await fireEvent.click(await screen.findByTestId('core-switch-CS-4a'));
		await fireEvent.input(await screen.findByTestId('change-password'), {
			target: { value: 'pw' }
		});
		net.error('GET /filters', 500, 'down');
		await fireEvent.click(screen.getByTestId('change-apply'));
		await screen.findByTestId('filters-stale');
	});
	it('an unreadable overview shows an error and no controls', async () => {
		net = mockFetch();
		net.error('GET /filters', 500, 'down');
		net.on('GET /settings/content', { body: content(false) });
		render(FiltersScreen);
		await screen.findByTestId('filters-failed');
		expect(screen.queryByTestId('core-switch-CS-4a')).toBeNull();
	});
});

describe('held items and adult', () => {
	it('adult holds are absent while 18+ is off, and nothing says they exist', async () => {
		setup(false);
		await screen.findByTestId(`queue-${H}`);
		expect(screen.queryByTestId(`queue-${HA}`)).toBeNull();
		expect(document.body.textContent).not.toContain('CS-5a');
		expect(screen.queryByTestId('filters-decisions')).toBeNull();
	});
	it('a page of only adult holds with more to come never says nothing is waiting', async () => {
		setup(false);
		net.on(
			'GET /filters/queue',
			{
				body: {
					decisions_30d: [],
					next_cursor: 'c1',
					quarantine: [
						{ hash: HA, rule: 'CS-5a', at: 1, expires_at: 2, sealed: true, adult_hold: true }
					]
				}
			},
			{ body: queue }
		);
		await screen.findByTestId(`queue-${H}`);
		expect(screen.queryByTestId(`queue-${HA}`)).toBeNull();
	});
	it('an unreadable setting counts as off', async () => {
		setup();
		net.error('GET /settings/content', 500, 'x');
		await screen.findByTestId(`queue-${H}`);
		expect(screen.queryByTestId(`queue-${HA}`)).toBeNull();
	});
	it('adult holds show when 18+ is on', async () => {
		setup(true);
		await screen.findByTestId(`queue-${HA}`);
	});
	it('only a clear true reads as on', () => {
		for (const v of [false, 'true', 1, null, undefined])
			expect(adultOn({ fields: { show_adult: { value: v } } })).toBe(false);
		expect(adultOn(null)).toBe(false);
		expect(adultOn({ fields: { show_adult: { value: true } } })).toBe(true);
	});
	it('the queue renders hashes only: no name, no image, until Reveal is used', async () => {
		setup(true);
		await screen.findByTestId(`queue-${H}`);
		expect(screen.getByTestId('filters-queue').querySelector('img')).toBeNull();
		expect(net.to('/filters/apply')).toHaveLength(0);
		expect(screen.queryByTestId('reveal-name')).toBeNull();
		expect(document.body.textContent).not.toContain('SECRET-NAME');
	});
});

describe('adding a rule', () => {
	it('an empty Always allow says so and sends nothing', async () => {
		setup();
		await fireEvent.click(await screen.findByTestId('allow-add'));
		await screen.findByText('Enter a search query.');
		expect(net.to('/filters/preview')).toHaveLength(0);
	});
	it('an empty query sends nothing', async () => {
		setup();
		await fireEvent.click(await screen.findByTestId('rule-add'));
		expect(net.to('/filters/preview')).toHaveLength(0);
	});
	it('a strengthening rule previews and needs no password', async () => {
		setup();
		job(strengthening());
		await screen.findByTestId('rule-add');
		await fireEvent.input(document.querySelector('input[name="rule-query"]')!, {
			target: { value: 'name:"bad"' }
		});
		await fireEvent.click(screen.getByTestId('rule-add'));
		await screen.findByTestId('change-apply');
		expect(screen.queryByTestId('change-password')).toBeNull();
	});
});

describe('too large to judge', () => {
	const HL = 'c'.repeat(40);
	const held = { hash: HL, rule: 'CS-0a', at: 1, expires_at: 2, sealed: true, adult_hold: false };
	it('says so, and is released only with the warning and the password', async () => {
		setup();
		net.on('GET /filters/queue', {
			body: { ...queue, quarantine: [held, ...queue.quarantine] }
		});
		const label = await screen.findByTestId(`queue-too-large-${HL}`);
		expect(label.textContent).toBe('Too large to judge');
		expect(screen.queryByTestId(`queue-fp-${HL}`)).toBeNull();
		expect(screen.getByTestId(`queue-fp-${H}`)).toBeTruthy();
		expect(screen.queryByTestId(`queue-too-large-${H}`)).toBeNull();
		// The server's warning for this hold, shown before the password is asked for.
		const warning =
			"This torrent is too large for the child-safety core to judge, so it was held. Releasing it removes the hold, and the next time it's seen it's held again unless it has become small enough to judge. Safer: keep it held.";
		job(weakening({ warning }));
		await fireEvent.click(screen.getByTestId(`queue-release-${HL}`));
		await screen.findByTestId('change-password');
		const dialog = screen.getByTestId('change-dialog');
		expect(dialog.textContent).toContain('too large for the child-safety core to judge');
		expect(dialog.textContent).toContain('held again');
		expect(net.to('/filters/apply')).toHaveLength(0);
	});
});

describe('exceptions that never apply', () => {
	const payload = { payload: '0'.repeat(16), never_applies: true };
	it('marks each, and says how to allow a torrent a child-safety rule holds', async () => {
		setup(false, {
			exceptions: [
				{ id: 3, rule: 'CS-4a', hashes: [H] },
				{ id: 4, rule: 'CS-4a', ...payload }
			]
		});
		const banner = await screen.findByTestId('exceptions-inactive');
		expect(banner.textContent).toContain('False positive');
		const row = screen.getByTestId('exception-4');
		await waitFor(() => expect(row.textContent).toContain("Doesn't apply"));
		expect(screen.getByTestId('exception-3').textContent).not.toContain("Doesn't apply");
	});

	it('has no banner for a pack rule’s', async () => {
		setup(false, { exceptions: [{ id: 4, rule: 'SP-2', ...payload }] });
		const row = await screen.findByTestId('exception-4');
		await waitFor(() => expect(row.textContent).toContain('too common'));
		expect(row.textContent).toContain("Doesn't apply");
		expect(screen.queryByTestId('exceptions-inactive')).toBeNull();
	});
});

describe('entries that wait for the whole file list', () => {
	it('says so once, and only when the server reports one', async () => {
		setup(false, { entries_wait_for_files: true });
		expect((await screen.findAllByTestId('entries-wait')).length).toBe(1);
	});
	it('says nothing otherwise', async () => {
		setup();
		await screen.findByTestId('filters-exceptions');
		expect(screen.queryByTestId('entries-wait')).toBeNull();
	});
});

describe('marking a torrent as abuse', () => {
	const open = async (sizes?: { files: number | null; bytes: number | null }) => {
		job(strengthening(sizes ? { blocks_sizes: sizes } : {}));
		await fireEvent.click(await screen.findByTestId(`queue-confirm-${H}`));
		return (await screen.findByTestId('effect-warning-text')).textContent ?? '';
	};
	it('says that every torrent with the same sizes is refused, and shows the sizes, before the count is in', async () => {
		setup();
		let answer: (reply: { body: unknown }) => void = () => {};
		net.on('GET /filters/same-sizes', () => new Promise((r) => (answer = r)));
		const text = await open({ files: 3, bytes: 9_000_000 });
		expect(text).toContain('every torrent whose files have exactly these sizes');
		expect(text).toContain('A harmless torrent can have the same sizes');
		expect(text).toContain('only if Lodestar finds them again');
		expect((await screen.findByTestId('same-sizes-files')).textContent).toBe('3');
		expect(screen.getByTestId('same-sizes-bytes').textContent).toMatch(/8\.58\sMiB/);
		expect(screen.getByTestId('same-sizes-stored').textContent?.trim()).toBe('Checking…');
		// The dialog doesn't wait for the count.
		expect(screen.getByTestId('change-apply').getAttribute('aria-disabled')).toBeNull();
		answer({ body: { stored: 1234 } });
		await waitFor(() =>
			expect(screen.getByTestId('same-sizes-stored').textContent?.trim()).toBe('1,234')
		);
		expect(net.to('/filters/same-sizes')[0]?.url).toContain(`hash=${H}`);
		expect(net.to('/filters/apply')).toHaveLength(0);
	});
	it("says not known for sizes that weren't kept, and for a count the server can't give", async () => {
		setup();
		net.on('GET /filters/same-sizes', { body: { stored: null } });
		await open({ files: null, bytes: null });
		await waitFor(() =>
			expect(screen.getByTestId('same-sizes-stored').textContent?.trim()).toBe('Not known')
		);
		expect(screen.getByTestId('same-sizes-files').textContent).toBe('Not known');
		expect(screen.getByTestId('same-sizes-bytes').textContent?.trim()).toBe('Not known');
	});
	it('says not known when the count fails', async () => {
		setup();
		net.error('GET /filters/same-sizes', 500, 'internal');
		await open({ files: 3, bytes: 9 });
		await waitFor(() =>
			expect(screen.getByTestId('same-sizes-stored').textContent?.trim()).toBe('Not known')
		);
	});
	it('says that only this torrent is refused when its sizes block no other', async () => {
		setup();
		expect(await open()).toContain('this exact torrent, and nothing else');
		expect(screen.queryByTestId('same-sizes')).toBeNull();
		expect(net.to('/filters/same-sizes')).toHaveLength(0);
	});
});

describe('the torrents you marked as abuse', () => {
	const H2 = 'd'.repeat(40);
	const H3 = 'e'.repeat(40);
	const entry = (over: Record<string, unknown> = {}) => ({
		hashes: [H],
		reported: false,
		added_at: 1_766_700_000,
		by_sizes: [],
		...over
	});
	const show = async (...pages: unknown[]) => {
		setup();
		net.on('GET /filters/confirmed', ...(pages.map((body) => ({ body })) as [{ body: unknown }]));
		expect(net.to('/filters/confirmed')).toHaveLength(0);
		await fireEvent.click(await screen.findByTestId('filters-mine-show'));
	};
	it('loads on the press, by hash, with what each refuses by its sizes', async () => {
		await show({
			entries: [
				entry({
					hashes: [H, H2],
					by_sizes: [{ files: 2, bytes: 4_000_000, dropped: 7, shared: true }]
				}),
				entry({
					hashes: [H3],
					reported: true,
					by_sizes: [{ files: null, bytes: null, dropped: 0, shared: false }]
				}),
				entry({ hashes: [HA] })
			],
			next_cursor: null
		});
		const both = await screen.findByTestId(`mine-${H}`);
		expect(both.textContent).toContain(H2);
		expect(both.textContent).toContain('Confirmed');
		expect(both.textContent).toMatch(/files 2, total 3\.81\sMiB\. Refused so far: 7/);
		expect(both.querySelector('[data-testid="mine-shared"]')).not.toBeNull();
		const old = screen.getByTestId(`mine-${H3}`);
		expect(old.textContent).toContain('Reported');
		expect(old.textContent).toContain("which aren't known. Refused so far: 0");
		expect(old.querySelector('[data-testid="mine-shared"]')).toBeNull();
		expect(screen.getByTestId(`mine-${HA}`).textContent).toContain('Refuses only this torrent');
	});
	it('takes one back with the password, both hashes together, and reads the list again', async () => {
		await show(
			{ entries: [entry({ hashes: [H, H2] })], next_cursor: null },
			{ entries: [], next_cursor: null }
		);
		job(weakening());
		await fireEvent.click(await screen.findByTestId(`mine-take-back-${H}`));
		const password = await screen.findByTestId('change-password');
		expect(document.body.textContent).toContain("Torrents it removed aren't restored");
		expect(screen.getByTestId('change-apply').className).toContain('btn-error');
		expect(net.to('/filters/apply')).toHaveLength(0);
		net.on('POST /filters/apply', { body: applied(weakening(), { removed: 2, released: 5 }) });
		await fireEvent.input(password, { target: { value: 'pw' } });
		await fireEvent.click(screen.getByTestId('change-apply'));
		expect((await screen.findByTestId('changed-released')).textContent?.trim()).toBe('5');
		expect(JSON.parse(net.to('/filters/apply')[0]?.body ?? '{}')).toMatchObject({
			change: { op: 'remove_cs1', hashes: [H, H2] }
		});
		await screen.findByTestId('mine-empty');
	});
	it('reads on from the cursor', async () => {
		await show(
			{ entries: [entry()], next_cursor: 'c1' },
			{ entries: [entry({ hashes: [H2] })], next_cursor: null }
		);
		await fireEvent.click(await screen.findByTestId('mine-more'));
		await screen.findByTestId(`mine-${H2}`);
		expect(screen.getByTestId(`mine-${H}`)).toBeTruthy();
		expect(screen.queryByTestId('mine-more')).toBeNull();
		expect(net.to('/filters/confirmed')[1]?.url).toContain('cursor=c1');
	});
	it("says so when it can't be loaded", async () => {
		setup();
		net.error('GET /filters/confirmed', 500, 'internal');
		await fireEvent.click(await screen.findByTestId('filters-mine-show'));
		await waitFor(() => expect(document.body.textContent).toContain("list couldn't be loaded"));
	});
	it("isn't offered when the list has no entry", async () => {
		setup(false, { cs1_entries: 0 });
		await screen.findByTestId('filters-cs1-count');
		expect(screen.queryByTestId('filters-mine-show')).toBeNull();
	});
});

describe("what was judged on a source's listing", () => {
	const drop = (hash: string, adult_hold = false) => ({
		hash,
		rule: 'CS-3a',
		at: 1_766_700_000,
		adult_hold,
		listed: true,
		pack_review: false
	});
	const queueOf = (listed: boolean | null) =>
		net.on('GET /filters/queue', {
			body: { ...queue, quarantine: [{ ...queue.quarantine[0], listed }] }
		});
	it('the review says so, and only where it is so', async () => {
		for (const listed of [true, false, null]) {
			const view = setup();
			queueOf(listed);
			await screen.findByTestId(`queue-${H}`);
			expect(screen.queryByTestId(`queue-listed-${H}`) !== null).toBe(listed === true);
			view.unmount();
		}
	});
	it('Reveal name says it before the password and with the name', async () => {
		setup();
		queueOf(true);
		job(weakening());
		await fireEvent.click(await screen.findByTestId(`queue-reveal-${H}`));
		const password = await screen.findByTestId('change-password');
		expect(screen.getByTestId('reveal-listed').textContent).toContain("from a source's listing");
		net.on('POST /filters/apply', { body: applied(weakening(), { name: 'Synthetic name' }) });
		await fireEvent.input(password, { target: { value: 'pw' } });
		await fireEvent.click(screen.getByTestId('change-apply'));
		await screen.findByTestId('reveal-name');
		expect(screen.getByTestId('reveal-listed')).toBeTruthy();
	});
	it("Reveal name doesn't say it of the torrent's own name", async () => {
		setup();
		queueOf(false);
		job(weakening());
		await fireEvent.click(await screen.findByTestId(`queue-reveal-${H}`));
		await screen.findByTestId('change-password');
		expect(screen.queryByTestId('reveal-listed')).toBeNull();
	});
	for (const adult of [false, true])
		it(`lists the drops by hash with their count, adult ones ${adult ? 'too' : 'left out'}`, async () => {
			setup(adult);
			net.on('GET /filters/tombstones', {
				body: {
					tombstones: [drop(H), drop(HA, true)],
					next_cursor: null,
					total: 9,
					total_adult: 2
				}
			});
			await fireEvent.click(await screen.findByTestId('listed-show'));
			await screen.findByTestId(`listed-${H}`);
			expect(screen.queryByTestId(`listed-${HA}`) !== null).toBe(adult);
			expect(screen.getByTestId('listed-count').textContent?.trim()).toBe(
				adult ? '9 blocked' : '7 blocked'
			);
			// Nothing there releases one.
			expect(screen.getByTestId('listed-drops').querySelector('button')).toBeNull();
			expect(net.to('/filters/tombstones')[0]?.url).toContain('listed=true');
		});
	it('takes the focus only when the press that showed the list lost it', async () => {
		for (const elsewhere of [false, true]) {
			setup();
			net.on('GET /filters/tombstones', {
				body: { tombstones: [], next_cursor: null, total: 0, total_adult: 0 }
			});
			const show = await screen.findByTestId('listed-show');
			const other = document.body.appendChild(document.createElement('input'));
			await fireEvent.click(show);
			if (elsewhere) other.focus();
			const list = await screen.findByTestId('listed-drops');
			await screen.findByTestId('listed-count');
			expect(document.activeElement).toBe(elsewhere ? other : list.querySelector('h3'));
			other.remove();
			cleanup();
		}
	});
	it('says when there is none, and reads on past a page of what is left out', async () => {
		setup();
		net.on(
			'GET /filters/tombstones',
			{ body: { tombstones: [drop(HA, true)], next_cursor: 'c1', total: 1, total_adult: 1 } },
			{ body: { tombstones: [], next_cursor: null, total: 1, total_adult: 1 } }
		);
		await fireEvent.click(await screen.findByTestId('listed-show'));
		await waitFor(() => expect(net.to('/filters/tombstones')).toHaveLength(2));
		expect(screen.getByTestId('listed-count').textContent).toContain('Nothing has been blocked');
	});
});
