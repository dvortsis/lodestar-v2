import { afterEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { mockFetch } from '../filters/flows/testing/fetch';
import WorkersScreen from './WorkersScreen.svelte';
import { list, worker } from './fixtures';
import type { WorkerList } from './logic';

configure({ defaultHidden: true, asyncUtilTimeout: 10_000 });
vi.setConfig({ testTimeout: 30_000 });

let net: ReturnType<typeof mockFetch>;
/** Whether the window is at least 640 px wide (a table) or narrower (cards). */
let wide = true;
function setup(l: WorkerList = list([worker(1, { name: 'alpha' })])) {
	vi.stubGlobal('matchMedia', (query: string) => ({
		matches: wide,
		media: query,
		addEventListener: () => {},
		removeEventListener: () => {}
	}));
	net = mockFetch();
	net.on('GET /workers', { body: l });
	return render(WorkersScreen);
}
const writes = () => net.sent.filter((s) => s.method !== 'GET');
const text = (el: Element) => el.textContent!.replace(/\s+/g, ' ').trim();
afterEach(() => {
	vi.unstubAllGlobals();
	wide = true;
});

async function openDrawer(name: string) {
	const table = await screen.findByTestId('workers-table');
	await fireEvent.click(within(table).getByRole('button', { name }));
	return screen.findByTestId('worker-drawer');
}

describe('Workers screen: the list', () => {
	it('lists problems first, with status as icon and text and no rate until two polls', async () => {
		setup(
			list([
				worker(1, { name: 'alpha' }),
				worker(2, { name: 'beta', status: 'offline' }),
				worker(3, { name: 'gamma', clock_skewed: true }),
				worker(4, { name: 'delta', status: 'quarantined' })
			])
		);
		const table = await screen.findByTestId('workers-table');
		const rows = within(table).getAllByRole('row').slice(1);
		expect(rows.map((r) => r.getAttribute('data-worker'))).toEqual(['4', '2', '3', '1']);
		expect(text(rows[0]!)).toContain('Quarantined');
		expect(text(rows[2]!)).toContain('Clock off');
		expect(rows[0]!.querySelector('svg')).toBeTruthy();
		expect(text(rows[3]!)).toContain('203.0.113.7');
		expect(text(rows[3]!)).toContain('—');
		expect(screen.queryByTestId('workers-cards')).toBeNull();
		expect(screen.getByTestId('workers-add')).toBeTruthy();
	});

	it('says VPN down, as icon and text, for a connected worker whose VPN is down', async () => {
		setup(
			list([
				worker(1, { name: 'alpha', vpn_down: true }),
				worker(2, { name: 'beta' }),
				// Offline: its last word isn't shown (the server sends false then too).
				worker(3, { name: 'gamma', status: 'offline', vpn_down: true })
			])
		);
		const table = await screen.findByTestId('workers-table');
		const row = (id: number) => table.querySelector(`tr[data-worker="${id}"]`)!;
		const down = row(1).querySelector('[data-vpn-down]')!;
		expect(text(down)).toBe('VPN down');
		expect(down.querySelector('svg')).toBeTruthy();
		expect(text(row(1))).toContain('Online');
		expect(row(2).querySelector('[data-vpn-down]')).toBeNull();
		expect(row(3).querySelector('[data-vpn-down]')).toBeNull();
	});

	it('shows cards instead of the table below 640 px, problems first', async () => {
		wide = false;
		setup(list([worker(1, { name: 'alpha' }), worker(2, { name: 'beta', status: 'offline' })]));
		const cards = await screen.findByTestId('workers-cards');
		const items = within(cards).getAllByRole('listitem');
		expect(items.map((li) => li.getAttribute('data-worker'))).toEqual(['2', '1']);
		expect(screen.queryByTestId('workers-table')).toBeNull();
	});

	it('says workers are off and how to turn them on, with no Add button', async () => {
		setup(list([], { allowed: false }));
		const off = await screen.findByTestId('workers-off');
		expect(text(off)).toContain('set enabled = true under [cluster] in config.toml');
		expect(screen.queryByTestId('workers-add')).toBeNull();
		expect(screen.queryByRole('button', { name: 'Add worker' })).toBeNull();
	});

	it('says why the port is not open yet, without the off notice', async () => {
		setup(
			list([], {
				allowed: false,
				start_failure: { step: 'bind', kind: 'addr_in_use', next_retry_at: 0 }
			})
		);
		await waitFor(() =>
			expect(text(screen.getByTestId('workers-start-failure'))).toContain(
				'another program is using the cluster port'
			)
		);
		expect(screen.queryByTestId('workers-off')).toBeNull();
	});

	it('offers to add the first worker when none has joined', async () => {
		setup(list([]));
		expect(await screen.findByText('No workers yet')).toBeTruthy();
		expect(screen.getAllByRole('button', { name: 'Add worker' })).toHaveLength(2);
	});

	it('says plainly when the list cannot be read, and tries again', async () => {
		net = mockFetch();
		net.on(
			'GET /workers',
			{ status: 500, body: { error: { code: 'internal', message: 'x' } } },
			{ body: list([worker(1, { name: 'alpha' })]) }
		);
		render(WorkersScreen);
		await fireEvent.click(await screen.findByRole('button', { name: 'Try again' }));
		// No matchMedia here, so the narrow layout: the cards.
		expect(await screen.findByTestId('workers-cards')).toBeTruthy();
	});
});

describe('Workers screen: the drawer', () => {
	it('shows the facts and pauses a worker with the server’s answer', async () => {
		setup();
		net.on('POST /workers/{id}/pause', {
			body: worker(1, { name: 'alpha', status: 'paused', paused: true })
		});
		const drawer = await openDrawer('alpha');
		expect(text(drawer.querySelector('[data-fact="cpu"]')!)).toBe('25%');
		expect(text(drawer.querySelector('[data-fact="clock"]')!)).toBe('In step');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Pause' }));
		// Resume took Pause's place, and focus with it.
		await waitFor(() =>
			expect(document.activeElement).toBe(within(drawer).getByRole('button', { name: 'Resume' }))
		);
		expect(writes().map((w) => `${w.method} ${w.path}`)).toEqual(['POST /workers/1/pause']);
	});

	it('offers Resume for a drained worker that is offline, and says why it stays stopped', async () => {
		const drained = worker(1, { name: 'alpha', status: 'offline', drained: true });
		setup(list([drained]));
		net.on('POST /workers/{id}/resume', { body: { ...drained, drained: false } });
		const drawer = await openDrawer('alpha');
		expect(text(drawer.querySelector('[data-status]')!)).toBe('Drained');
		expect(within(drawer).getByText(/stops again each time it starts/)).toBeTruthy();
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Resume' }));
		await waitFor(() => expect(text(drawer.querySelector('[data-status]')!)).toBe('Offline'));
		expect(within(drawer).queryByRole('button', { name: 'Resume' })).toBeNull();
		expect(writes().map((w) => w.path)).toEqual(['/workers/1/resume']);
	});

	it.each([
		['admin', 'By an admin'],
		['reverify_failed', "A result it sent didn't match what this server found"],
		['unreadable', "Its saved state couldn't be read"]
	] as const)('says why a worker is quarantined: %s', async (reason, words) => {
		const since = reason === 'unreadable' ? null : 1;
		setup(
			list([worker(1, { name: 'alpha', status: 'quarantined', quarantine: { reason, since } })])
		);
		const drawer = await openDrawer('alpha');
		expect(text(drawer.querySelector('[data-fact="quarantine"]')!)).toContain(words);
		// Since when, unless its saved state couldn't be read.
		expect(drawer.querySelectorAll('[data-fact="quarantine"] time')).toHaveLength(since ? 1 : 0);
	});

	it('says the worker stopped crawling on its own while its VPN is down', async () => {
		setup(list([worker(1, { name: 'alpha', vpn_down: true })]));
		const drawer = await openDrawer('alpha');
		expect(text(drawer.querySelector('[data-vpn-down]')!)).toBe('VPN down');
		expect(within(drawer).getByText(/resumes when the VPN is back/)).toBeTruthy();
	});

	it('says nothing of a VPN for a worker whose VPN is up', async () => {
		setup();
		const drawer = await openDrawer('alpha');
		expect(drawer.querySelector('[data-vpn-down]')).toBeNull();
		expect(within(drawer).queryByText(/resumes when the VPN is back/)).toBeNull();
	});

	it('says why a refused action changed nothing', async () => {
		setup();
		net.error('POST /workers/{id}/drain', 409, 'worker_offline');
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Drain' }));
		expect(
			await within(drawer).findByText(
				"alpha isn't connected, so it can't be drained. Try again once it's online."
			)
		).toBeTruthy();
		expect(within(drawer).getByRole('button', { name: 'Drain' })).toBeTruthy();
	});

	it('asks once in a line before quarantining, starting on Cancel', async () => {
		setup();
		net.on('POST /workers/{id}/quarantine', {
			body: worker(1, {
				name: 'alpha',
				status: 'quarantined',
				quarantine: { reason: 'admin', since: 1 }
			})
		});
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Quarantine' }));
		const ask = await within(drawer).findByTestId('worker-quarantine-ask');
		await waitFor(() =>
			expect(document.activeElement).toBe(within(ask).getByRole('button', { name: 'Cancel' }))
		);
		await fireEvent.click(within(ask).getByRole('button', { name: 'Cancel' }));
		expect(within(drawer).queryByTestId('worker-quarantine-ask')).toBeNull();
		expect(writes()).toHaveLength(0);
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Quarantine' }));
		await fireEvent.click(await within(drawer).findByTestId('worker-quarantine-confirm'));
		await waitFor(() =>
			expect(within(drawer).getByRole('button', { name: 'Release…' })).toBeTruthy()
		);
		expect(writes().map((w) => w.path)).toEqual(['/workers/1/quarantine']);
	});

	it('shows no actions while workers are off', async () => {
		setup(list([worker(1, { name: 'alpha', status: 'offline' })], { allowed: false }));
		const drawer = await openDrawer('alpha');
		expect(within(drawer).queryByRole('button', { name: 'Pause' })).toBeNull();
		expect(within(drawer).queryByTestId('worker-danger')).toBeNull();
	});

	it('saves only the budget fields that changed, and checks their range', async () => {
		setup();
		net.on('PATCH /workers/{id}', { body: worker(1, { name: 'alpha', pool_cap: 8 }) });
		const drawer = await openDrawer('alpha');
		const pool = within(drawer).getByTestId('budget-pool_cap') as HTMLInputElement;
		const cpu = within(drawer).getByTestId('budget-cpu_permille') as HTMLInputElement;
		await fireEvent.input(cpu, { target: { value: '0' } });
		await fireEvent.click(within(drawer).getByTestId('budget-save'));
		expect(await within(drawer).findByText('Enter a whole number from 1 to 1,000.')).toBeTruthy();
		expect(writes()).toHaveLength(0);
		await fireEvent.input(cpu, { target: { value: '1000' } });
		await fireEvent.input(pool, { target: { value: '8' } });
		await fireEvent.click(within(drawer).getByTestId('budget-save'));
		expect(await within(drawer).findByText('Saved.')).toBeTruthy();
		expect(writes().map((w) => [w.method, w.path, JSON.parse(w.body!)])).toEqual([
			['PATCH', '/workers/1', { pool_cap: 8 }]
		]);
	});
});

describe('Workers screen: the Danger zone', () => {
	it('revokes after a confirmation that starts on Cancel and names the leases', async () => {
		setup();
		net.on('POST /workers/{id}/revoke', {
			body: { id: 1, name: 'alpha', certificates: 1, gone_within_secs: 10, leases_returned: 3 }
		});
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Revoke…' }));
		const dlg = await screen.findByRole('dialog', { name: 'Revoke alpha?' });
		await waitFor(() =>
			expect(document.activeElement).toBe(within(dlg).getByRole('button', { name: 'Cancel' }))
		);
		expect(text(dlg)).toContain('The 3 leases it holds go back to the other workers.');
		expect(within(dlg).getByTestId('revoke-purge-first').textContent).toContain('purge it instead');
		await fireEvent.click(within(dlg).getByTestId('revoke-confirm'));
		expect(
			await within(dlg).findByText(/alpha is revoked\. Its connection closes within 10 seconds\./)
		).toBeTruthy();
		await waitFor(() =>
			expect(document.activeElement).toBe(within(dlg).getByTestId('revoke-close'))
		);
		expect(writes().map((w) => w.path)).toEqual(['/workers/1/revoke']);
	});

	it('says one second and one lease in the singular', async () => {
		setup();
		net.on('POST /workers/{id}/revoke', {
			body: { id: 1, name: 'alpha', certificates: 1, gone_within_secs: 1, leases_returned: 1 }
		});
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Revoke…' }));
		const dlg = await screen.findByRole('dialog', { name: 'Revoke alpha?' });
		await fireEvent.click(within(dlg).getByTestId('revoke-confirm'));
		expect(
			await within(dlg).findByText(/alpha is revoked\. Its connection closes within 1 second\./)
		).toBeTruthy();
		expect(text(dlg)).toContain('1 lease went back to the other workers.');
	});

	it('keeps a revoked worker on screen, marked gone, with no actions', async () => {
		setup();
		net.on('GET /workers', { body: list([worker(1, { name: 'alpha' })]) }, { body: list([]) });
		net.on('POST /workers/{id}/revoke', {
			body: { id: 1, name: 'alpha', certificates: 1, gone_within_secs: 10, leases_returned: 0 }
		});
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Revoke…' }));
		const dlg = await screen.findByRole('dialog', { name: 'Revoke alpha?' });
		await fireEvent.click(within(dlg).getByTestId('revoke-confirm'));
		expect(await within(drawer).findByText('This worker is no longer on the list.')).toBeTruthy();
		expect(within(drawer).queryByRole('button', { name: 'Pause' })).toBeNull();
		expect(within(drawer).queryByTestId('worker-danger')).toBeNull();
	});

	it('purges with the counts first, the password asked, and the job followed to the end', async () => {
		setup();
		net.on('GET /workers/{id}/purge/preview', (req) => ({
			body: {
				id: 1,
				name: 'alpha',
				revokes: true,
				stored: { torrents: 12, with_claims: 2 },
				upgraded: 0,
				unattributed: req.url.includes('unattributed=true')
					? { torrents: 5, with_claims: 0 }
					: null,
				// The server's totals: the dialog shows one and never adds the counts up itself.
				total: 12,
				total_with_unattributed: req.url.includes('unattributed=true') ? 17 : null
			}
		}));
		const job = (state: string, stage: string) => ({
			id: 7,
			kind: 'worker_purge',
			state,
			worker_purge: {
				worker: 1,
				name: 'alpha',
				stage,
				torrents_deleted: 12,
				unattributed_deleted: state === 'done' ? 5 : 0,
				torrents_deleted_total: state === 'done' ? 17 : 12,
				insights_rows_deleted: 4
			}
		});
		net.on('POST /workers/{id}/purge', { status: 202, body: job('running', 'removing') });
		net.on('GET /jobs/{id}', { body: job('done', 'purged') });
		const drawer = await openDrawer('alpha');
		await fireEvent.click(
			within(drawer).getByRole('button', { name: 'Purge data from this worker…' })
		);
		const dlg = await screen.findByRole('dialog', { name: 'Purge data from alpha?' });
		expect(await within(dlg).findByText('12 torrents it stored')).toBeTruthy();
		expect(within(dlg).getByTestId('worker-purge-confirm').textContent).toContain(
			'Delete 12 torrents from alpha'
		);
		await fireEvent.click(within(dlg).getByTestId('worker-purge-unattributed'));
		expect(
			await within(dlg).findByText('5 more torrents that no worker is recorded for')
		).toBeTruthy();
		expect(within(dlg).getByTestId('worker-purge-confirm').textContent).toContain(
			'Delete 17 torrents from alpha'
		);
		await fireEvent.click(within(dlg).getByTestId('worker-purge-confirm'));
		expect(await within(dlg).findByText('Enter your password.')).toBeTruthy();
		const pw = within(dlg).getByTestId('worker-purge-password') as HTMLInputElement;
		await fireEvent.input(pw, { target: { value: 'hunter2' } });
		await fireEvent.click(within(dlg).getByTestId('worker-purge-confirm'));
		expect(await within(dlg).findByText('alpha is purged. 17 torrents were deleted.')).toBeTruthy();
		const post = writes().find((w) => w.path === '/workers/1/purge')!;
		expect(JSON.parse(post.body!)).toEqual({ password: 'hunter2', unattributed: true });
	});

	it('clears a wrong password and says so', async () => {
		setup(
			list([
				worker(1, {
					name: 'alpha',
					status: 'quarantined',
					quarantine: { reason: 'admin', since: 1 }
				})
			])
		);
		net.error('POST /workers/{id}/release', 401, 'bad_password');
		const drawer = await openDrawer('alpha');
		await fireEvent.click(within(drawer).getByRole('button', { name: 'Release…' }));
		const dlg = await screen.findByRole('dialog', { name: 'Release alpha?' });
		const pw = within(dlg).getByTestId('release-password') as HTMLInputElement;
		await fireEvent.input(pw, { target: { value: 'nope' } });
		await fireEvent.click(within(dlg).getByTestId('release-confirm'));
		expect(await within(dlg).findByText("That password isn't right.")).toBeTruthy();
		expect(pw.value).toBe('');
	});
});
