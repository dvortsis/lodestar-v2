import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { setSession } from './session.svelte';

const nav = vi.hoisted(() => ({ toSetup: vi.fn(), toLoginFrom: vi.fn(), toNext: vi.fn() }));
vi.mock('./nav', () => nav);
vi.mock('$app/paths', () => ({ resolve: (path: string) => path }));
vi.mock('$app/navigation', () => ({ beforeNavigate: () => {}, goto: vi.fn() }));
import WelcomePage from './WelcomePage.svelte';

vi.setConfig({ testTimeout: 20_000 });
configure({ asyncUtilTimeout: 10_000 });

const json = (body: unknown, status = 200) =>
	new Response(JSON.stringify(body), {
		status,
		headers: { 'Content-Type': 'application/json' }
	});
const START = { waiting: false, restart_required: false, container: false, interfaces: [] };
const reply = (setup_required = false, logged_in = true, notice_required = false) =>
	new Response(JSON.stringify({ setup_required, logged_in, notice_required }), {
		status: 200,
		headers: { 'Content-Type': 'application/json' }
	});
/** A server that is signed in: `at` holds what each path answers, `sent` what was posted. */
function serve(over: Record<string, unknown> = {}) {
	const at: Record<string, unknown> = {
		'/auth': { setup_required: false, logged_in: true, notice_required: false },
		'/crawler/start': START,
		'/crawler': { state: 'running', interface: null },
		...over
	};
	const sent: { path: string; body: unknown }[] = [];
	const fetch = vi.fn(async (url: RequestInfo | URL, init?: RequestInit) => {
		const path = String(url).replace('/api/v1', '');
		const post = init?.method === 'POST';
		if (post) sent.push({ path, body: init.body ? JSON.parse(init.body as string) : null });
		const found = at[post ? `POST ${path}` : path];
		if (found instanceof Response) return found.clone();
		return found === undefined
			? json({ error: { code: 'not_found', message: 'no' } }, 404)
			: json(found);
	});
	vi.stubGlobal('fetch', fetch);
	return { at, sent, fetch };
}

beforeEach(() => {
	history.replaceState(null, '', '/welcome');
	sessionStorage.clear();
	vi.clearAllMocks();
	setSession('unknown');
});
afterEach(() => vi.unstubAllGlobals());

it('checks authentication before showing the wizard and focuses its heading', async () => {
	let finish!: (value: Response) => void;
	const fetch = vi.fn<typeof globalThis.fetch>((url) =>
		url === '/api/v1/auth'
			? new Promise<Response>((resolve) => {
					finish = resolve;
				})
			: Promise.resolve(json(url === '/api/v1/crawler/start' ? START : { state: 'running' }))
	);
	vi.stubGlobal('fetch', fetch);
	render(WelcomePage);
	expect(screen.queryByText('Finish setting up')).toBeNull();
	finish(reply());
	const heading = await screen.findByRole('heading', { level: 1, name: 'Finish setting up' });
	await waitFor(() => expect(document.activeElement).toBe(heading));
	await screen.findByRole('heading', { level: 2, name: 'Network check' });
	expect(fetch.mock.calls[0]![0]).toBe('/api/v1/auth');
	expect(fetch.mock.calls.filter(([url]) => url === '/api/v1/auth')).toHaveLength(1);
});

it.each([true, false])(
	'redirects a direct signed-out visit (setup required: %s)',
	async (setup) => {
		vi.stubGlobal(
			'fetch',
			vi.fn(async () => reply(setup, false))
		);
		render(WelcomePage);
		await waitFor(() => expect(setup ? nav.toSetup : nav.toLoginFrom).toHaveBeenCalledOnce());
		if (!setup) expect(nav.toLoginFrom).toHaveBeenCalledWith('/welcome');
		expect(screen.queryByText('Finish setting up')).toBeNull();
	}
);

it('goes to the sign-in page, which shows it, while the Legal Notice is pending', async () => {
	vi.stubGlobal(
		'fetch',
		vi.fn(async () => reply(false, true, true))
	);
	render(WelcomePage);
	await waitFor(() => expect(nav.toLoginFrom).toHaveBeenCalledWith('/welcome'));
	expect(screen.queryByText('Finish setting up')).toBeNull();
});

it('offers retry after an auth failure without claiming success', async () => {
	const server = serve();
	server.fetch.mockRejectedValueOnce(new Error('offline'));
	render(WelcomePage);
	await screen.findByRole('alert');
	expect(screen.getByRole('heading', { level: 1, name: 'Checking this instance…' })).toBeTruthy();
	await waitFor(() =>
		expect(document.activeElement).toBe(screen.getByRole('button', { name: 'Retry' }))
	);
	await fireEvent.click(screen.getByRole('button', { name: 'Retry' }));
	await screen.findByRole('heading', { name: 'Finish setting up' });
});

it('does not redirect or focus after leaving during the auth check', async () => {
	let finish!: (value: Response) => void;
	vi.stubGlobal(
		'fetch',
		vi.fn(
			() =>
				new Promise<Response>((resolve) => {
					finish = resolve;
				})
		)
	);
	const { unmount } = render(WelcomePage);
	unmount();
	finish(reply(true, false));
	for (let i = 0; i < 20; i++) await Promise.resolve();
	expect(nav.toSetup).not.toHaveBeenCalled();
});

describe('the question before the first crawl', () => {
	const WAITING = { ...START, waiting: true };
	const title = { level: 1, name: 'Do you use a VPN?' };
	const press = async (name: string | RegExp) =>
		fireEvent.click(await screen.findByRole('button', { name }));

	it('comes before the wizard, and "No, start now" is one click', async () => {
		const server = serve({ '/crawler/start': WAITING, 'POST /crawler/start': START });
		render(WelcomePage);
		const heading = await screen.findByRole('heading', title);
		await waitFor(() => expect(document.activeElement).toBe(heading));
		expect(screen.queryByText('Finish setting up')).toBeNull();
		await press('No, start now');
		await screen.findByRole('heading', { level: 1, name: 'Finish setting up' });
		expect(server.sent).toEqual([{ path: '/crawler/start', body: { vpn: false } }]);
		expect(screen.queryByTestId('wizard-hold')).toBeNull();
	});

	it('"Not yet" sends nothing, and the wizard says that nothing crawls', async () => {
		const server = serve({ '/crawler/start': WAITING });
		render(WelcomePage);
		await press('Not yet');
		await screen.findByRole('heading', { level: 1, name: 'Finish setting up' });
		expect(screen.getByTestId('wizard-hold').textContent).toContain("Crawling hasn't started");
		await screen.findByText('This check runs once crawling starts.');
		expect(server.fetch.mock.calls.some(([u]) => String(u).includes('/network/check'))).toBe(false);
		expect(server.sent).toEqual([]);
		await press('Answer');
		await screen.findByRole('heading', title);
	});

	it('goes on to where the person was going, not to the wizard', async () => {
		for (const button of ['Not yet', 'No, start now']) {
			nav.toNext.mockClear();
			history.replaceState(null, '', '/welcome?next=%2Fsearch%3Fq%3Da');
			serve({ '/crawler/start': WAITING, 'POST /crawler/start': START });
			const { unmount } = render(WelcomePage);
			await press(button);
			await waitFor(() => expect(nav.toNext).toHaveBeenCalledExactlyOnceWith('/search?q=a'));
			expect(screen.queryByText('Finish setting up')).toBeNull();
			unmount();
		}
	});

	it('is not sent round to itself', async () => {
		for (const next of ['/welcome', '/./welcome']) {
			nav.toNext.mockClear();
			history.replaceState(null, '', `/welcome?next=${encodeURIComponent(next)}`);
			serve();
			const { unmount } = render(WelcomePage);
			await screen.findByRole('heading', { level: 1, name: 'Finish setting up' });
			expect(nav.toNext).not.toHaveBeenCalled();
			unmount();
		}
	});

	it('never leaves for another site', async () => {
		history.replaceState(null, '', '/welcome?next=%2F%2Fevil.example');
		serve();
		render(WelcomePage);
		await waitFor(() => expect(nav.toNext).toHaveBeenCalledExactlyOnceWith('/'));
	});

	it('says so when the question cannot be read, instead of going past it', async () => {
		const server = serve({ '/crawler/start': json({}, 500) });
		render(WelcomePage);
		await screen.findByRole('alert');
		expect(screen.queryByText('Finish setting up')).toBeNull();
		server.at['/crawler/start'] = WAITING;
		await press('Retry');
		await screen.findByRole('heading', title);
	});

	it('says why nothing crawls when the interface is gone after the restart', async () => {
		serve({
			'/crawler': {
				state: 'vpn_down',
				interface: { interface: 'wg0', state: 'down', reason: 'missing' }
			}
		});
		render(WelcomePage);
		const hold = await screen.findByTestId('wizard-hold');
		expect(hold.textContent).toContain("wg0 isn't there");
		expect(hold.textContent).toContain('Crawling stopped');
	});
});
