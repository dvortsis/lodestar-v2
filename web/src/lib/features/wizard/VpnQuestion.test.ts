import { afterEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor } from '@testing-library/svelte';

vi.mock('../restart/RestartingPage.svelte', async () => ({
	default: (await import('./testing/Restarting.svelte')).default
}));
import VpnQuestion from './VpnQuestion.svelte';

vi.setConfig({ testTimeout: 20_000 });
configure({ asyncUtilTimeout: 10_000 });

const START = {
	waiting: true,
	restart_required: false,
	container: false,
	interfaces: [
		{ name: 'wg0', address: '10.8.0.2', vpn: true },
		{ name: 'eth0', address: '192.168.1.5', vpn: false }
	]
};
const HELD = { ...START, waiting: false, restart_required: true, interfaces: [] };
const system = (available: boolean, hint: string | null = null) => ({
	restart: { available, hint, estimated_seconds: 3, method: available ? 'supervised' : 'manual' },
	restart_required: ['crawler.interface'],
	address_change: null,
	started_at: 100
});

type Answer = { status?: number; body: unknown };
function show(start: typeof START, at: Record<string, Answer>) {
	const sent: string[] = [];
	const bodies: unknown[] = [];
	vi.stubGlobal(
		'fetch',
		vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
			const key = `${init?.method ?? 'GET'} ${String(url).replace('/api/v1', '')}`;
			sent.push(key);
			if (init?.body) bodies.push(JSON.parse(init.body as string));
			const a = at[key] ?? { status: 404, body: { error: { code: 'not_found', message: 'no' } } };
			return new Response(JSON.stringify(a.body), {
				status: a.status ?? 200,
				headers: { 'Content-Type': 'application/json' }
			});
		})
	);
	const started = vi.fn();
	const later = vi.fn();
	render(VpnQuestion, { start, started, later });
	return { at, sent, bodies, started, later };
}
const button = (name: string) => screen.getByRole('button', { name });
afterEach(() => vi.unstubAllGlobals());

describe('VpnQuestion', () => {
	it('starts with one click on No', async () => {
		const t = show(START, { 'POST /crawler/start': { body: { ...START, waiting: false } } });
		await fireEvent.click(button('No, start now'));
		await waitFor(() => expect(t.started).toHaveBeenCalledOnce());
		expect(t.bodies).toEqual([{ vpn: false }]);
	});

	const lost = { status: 502, body: { error: { code: 'bad_gateway', message: 'no' } } };

	it('says so when the answer was not saved, and stays', async () => {
		const t = show(START, {
			'POST /crawler/start': lost,
			'GET /crawler/start': { body: START }
		});
		await fireEvent.click(button('No, start now'));
		expect((await screen.findByRole('alert')).textContent).toContain("Your answer wasn't saved");
		expect(t.started).not.toHaveBeenCalled();
		expect(t.later).not.toHaveBeenCalled();
	});

	it('goes on when only the reply was lost', async () => {
		const t = show(START, {
			'POST /crawler/start': lost,
			'GET /crawler/start': { body: { ...START, waiting: false } }
		});
		await fireEvent.click(button('No, start now'));
		await waitFor(() => expect(t.started).toHaveBeenCalledOnce());
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('goes to the restart when only the reply was lost, once the server confirms the connection', async () => {
		const t = show(START, {
			'POST /crawler/start': lost,
			'GET /system': { body: system(false, 'Close Lodestar and start it again.') }
		});
		// The second time it answers: the connection is the one in use after the restart.
		t.at['GET /crawler/start'] = { body: HELD };
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		const posts = () => t.sent.filter((s) => s === 'POST /crawler/start').length;
		const click = fireEvent.click(button('Start crawling'));
		await waitFor(() => expect(posts()).toBeGreaterThan(0));
		t.at['POST /crawler/start'] = { body: HELD };
		await click;
		await screen.findByText('Close Lodestar and start it again.');
		expect(posts()).toBe(2);
		expect(t.started).not.toHaveBeenCalled();
	});

	it('says it is not known when the reply is lost twice for a chosen connection', async () => {
		const t = show(START, {
			'POST /crawler/start': lost,
			'GET /crawler/start': { body: { ...START, waiting: false } }
		});
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Start crawling'));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain("isn't known whether your answer was saved");
		expect(t.sent.filter((s) => s === 'POST /crawler/start')).toHaveLength(2);
		expect(t.started).not.toHaveBeenCalled();
	});

	it('says it is not known when the reply was lost and the second try is refused', async () => {
		const t = show(START, { 'POST /crawler/start': lost });
		// Its first reply is lost; by the time it asks again, the session has ended.
		const real = fetch;
		vi.stubGlobal(
			'fetch',
			vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
				const answer = await real(url, init);
				if (init?.method === 'POST')
					t.at['POST /crawler/start'] = {
						status: 403,
						body: { error: { code: 'forbidden', message: 'No longer allowed.' } }
					};
				return answer;
			})
		);
		t.at['GET /crawler/start'] = { body: { ...START, waiting: false } };
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Start crawling'));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain("isn't known whether your answer was saved");
		expect(t.sent.filter((s) => s === 'POST /crawler/start')).toHaveLength(2);
	});

	it('says it is not known when the server does not reply at all', async () => {
		const t = show(START, { 'POST /crawler/start': lost, 'GET /crawler/start': lost });
		await fireEvent.click(button('No, start now'));
		const alert = await screen.findByRole('alert');
		expect(alert.textContent).toContain("isn't known whether your answer was saved");
		expect(alert.textContent).not.toContain("hasn't started");
		expect(t.started).not.toHaveBeenCalled();
	});

	it('points to the other connections when none looks like a VPN', async () => {
		show({ ...START, interfaces: START.interfaces.slice(1) }, {});
		await fireEvent.click(button('Yes'));
		expect(screen.getByTestId('vpn-none').textContent).toContain(
			'look under Show other connections'
		);
	});

	it('gives the reason when the server refuses the choice', async () => {
		show(START, {
			'POST /crawler/start': {
				status: 400,
				body: { error: { code: 'invalid_setting', message: "wg0 can't be used here." } }
			}
		});
		await fireEvent.click(button('No, start now'));
		expect((await screen.findByRole('alert')).textContent).toContain("wg0 can't be used here.");
	});

	it('never passes for a success when it was answered elsewhere meanwhile', async () => {
		const t = show(START, {
			'POST /crawler/start': {
				status: 409,
				body: { error: { code: 'already_answered', message: 'no' } }
			}
		});
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Start crawling'));
		await screen.findByText(/your choice wasn't saved/);
		expect(t.started).not.toHaveBeenCalled();
		expect(screen.getByRole('link', { name: /Settings/ }).getAttribute('href')).toBe(
			'/settings/crawler'
		);
		// The other answer may wait for a restart of its own: said, not passed over.
		t.at['GET /crawler/start'] = { body: HELD };
		t.at['GET /system'] = { body: system(true) };
		await fireEvent.click(button('Continue'));
		await screen.findByRole('button', { name: 'Restart now' });
		expect(t.started).not.toHaveBeenCalled();
	});

	it('offers the VPN connections first, and picks none for the person', async () => {
		show(START, {});
		await fireEvent.click(button('Yes'));
		await waitFor(() =>
			expect(document.activeElement?.textContent).toContain('Crawl only through your VPN')
		);
		expect((button('Start crawling') as HTMLButtonElement).disabled).toBe(true);
		expect(screen.getByLabelText('wg0 (10.8.0.2)')).toBeTruthy();
		expect(screen.getByLabelText('eth0 (192.168.1.5)').closest('details')).toBeTruthy();
		await fireEvent.click(button('Back'));
		await waitFor(() => expect(document.activeElement).toBe(button('Yes')));
	});

	it('restarts once for a chosen connection', async () => {
		const t = show(START, {
			'POST /crawler/start': { body: HELD },
			'GET /system': { body: system(true) },
			'POST /system/restart': { status: 202, body: { estimated_seconds: 3 } }
		});
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Start crawling'));
		await screen.findByTestId('restarting');
		expect(t.bodies[0]).toEqual({ vpn: true, interface: 'wg0' });
		expect(t.sent).toEqual(['POST /crawler/start', 'GET /system', 'POST /system/restart']);
		expect(t.started).not.toHaveBeenCalled();
	});

	it('says how to restart by hand when Lodestar cannot, and that nothing crawls', async () => {
		const t = show(START, {
			'POST /crawler/start': { body: HELD },
			'GET /system': { body: system(false, 'Close Lodestar and start it again.') }
		});
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Start crawling'));
		await screen.findByText('Close Lodestar and start it again.');
		expect(screen.getByRole('heading', { level: 1 }).textContent).toContain('One restart');
		expect(screen.getByTestId('vpn-question').textContent).toContain('nothing crawls until then');
		expect(screen.queryByRole('button', { name: 'Restart now' })).toBeNull();
		expect(t.sent).not.toContain('POST /system/restart');
		await fireEvent.click(button('Continue without crawling'));
		expect(t.later).toHaveBeenCalledOnce();
		expect(t.started).not.toHaveBeenCalled();
	});

	it('keeps the restart to try again when it failed, and starts none unasked', async () => {
		const t = show(HELD, {
			'GET /system': { body: system(true) },
			'POST /system/restart': {
				status: 409,
				body: { error: { code: 'restart_failed', message: 'The restart failed.' } }
			}
		});
		await waitFor(() => expect(t.sent).toEqual(['GET /system']));
		await fireEvent.click(button('Restart now'));
		await screen.findByText('The restart failed.');
		expect(button('Restart now')).toBeTruthy();
	});

	it('looks again, and drops a pick that is gone', async () => {
		show(START, { 'GET /crawler/start': { body: { ...START, interfaces: [] } } });
		await fireEvent.click(button('Yes'));
		await fireEvent.click(screen.getByLabelText('wg0 (10.8.0.2)'));
		await fireEvent.click(button('Look for connections again'));
		await screen.findByText('No VPN connection found. Connect your VPN, then look again.');
		expect(screen.getByText('Looked again. The list is up to date.')).toBeTruthy();
		expect((button('Start crawling') as HTMLButtonElement).disabled).toBe(true);
	});

	it('in a container points to a VPN container, and needs no pick', async () => {
		const t = show(
			{ ...START, container: true },
			{ 'POST /crawler/start': { body: { ...START, waiting: false } } }
		);
		await fireEvent.click(button('Yes'));
		expect(screen.getByTestId('vpn-question').textContent).toContain('gluetun');
		expect(screen.queryByRole('radio')).toBeNull();
		await fireEvent.click(button('Start crawling'));
		await waitFor(() => expect(t.started).toHaveBeenCalledOnce());
		expect(t.bodies).toEqual([{ vpn: true }]);
	});
});
