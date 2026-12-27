// X-source-says-listener: a source refused at its address on this computer says why in its row, and
// leads to the approval a connection test offers.
import { afterEach, beforeEach, describe, expect, it } from 'vitest';
import {
	cleanup,
	configure,
	fireEvent,
	render,
	screen,
	waitFor,
	within
} from '@testing-library/svelte';
import { approvals } from '../settings/screens2/listeners.svelte';
import SourceRow from './SourceRow.svelte';
import { dht, source } from './fixtures';
import type { Source } from './sources';

configure({ asyncUtilTimeout: 10_000 });

const PROWLARR = { port: 9696, kind: 'account', id: '998', name: 'prowlarr' };
type Answer = { status: number; body: unknown };
let answers: Record<string, Answer>;
let sent: { key: string; body: unknown }[];
const realFetch = globalThis.fetch;

beforeEach(() => {
	approvals.reset();
	sent = [];
	answers = { 'GET /settings/listeners': { status: 200, body: { approvals: [] } } };
	globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
		const req = input instanceof Request ? input : undefined;
		const url = new URL(req?.url ?? String(input), 'http://localhost');
		const method = init?.method ?? req?.method ?? 'GET';
		const key = `${method} ${url.pathname.replace(/^\/api\/v1/, '')}`;
		const text = init?.body ? String(init.body) : await req?.clone().text();
		sent.push({ key, body: text ? JSON.parse(text) : undefined });
		const a = answers[key] ?? {
			status: 404,
			body: { error: { code: 'not_found', message: key } }
		};
		return new Response(JSON.stringify(a.body), {
			status: a.status,
			headers: { 'content-type': 'application/json' }
		});
	}) as typeof fetch;
});
afterEach(() => {
	cleanup();
	globalThis.fetch = realFetch;
});

const row = (failure: string | null, over: Partial<Source> = {}) =>
	render(SourceRow, {
		source: source({
			id: 5,
			name: 'Prowlarr / Jackett',
			consent: 'account',
			enabled: true,
			state: 'enabled',
			endpoints: ['http://127.0.0.1:9696'],
			health: { ...dht.health, last_failure: failure },
			...over
		}),
		busy: false,
		onenable: async () => true,
		onpriority: async () => true,
		onsetup: () => {},
		onpurge: () => {},
		onsettings: () => {}
	});
const note = () => screen.findByTestId('source-5-listener');
const see = { name: /^See who runs it/ };

describe('a source refused at its address on this computer', () => {
	it('says why on its line, and approves who listens there with the password', async () => {
		answers['POST /sources/5/listener'] = { status: 200, body: { listener: PROWLARR } };
		answers['POST /settings/listener/approve'] = { status: 200, body: PROWLARR };
		row('listener_untrusted');
		const n = await note();
		expect(n.textContent).toContain("so Lodestar won't send its key there");
		await fireEvent.click(within(n).getByRole('button', see));
		const panel = await screen.findByTestId('listener-approval');
		// Announced: the step opens below.
		expect(within(n).getAllByRole('status')[0]?.textContent).toContain(
			'Found who listens on port 9696.'
		);
		expect(panel.textContent).toContain(
			'Another account on this computer, prowlarr, is listening on port 9696.'
		);
		answers['GET /settings/listeners'] = { status: 200, body: { approvals: [PROWLARR] } };
		await fireEvent.click(within(panel).getByRole('checkbox'));
		await fireEvent.input(within(panel).getByLabelText('Your Lodestar password'), {
			target: { value: 'correct horse' }
		});
		// It doesn't test again here, so it doesn't say it does.
		await fireEvent.click(within(panel).getByRole('button', { name: 'Approve' }));
		await waitFor(() => expect(n.textContent).toContain('Lodestar tries again within 15 minutes.'));
		expect(n.textContent).toContain('Approved: prowlarr on port 9696');
		expect(n.textContent).not.toContain("won't send its key");
		expect(sent.find((s) => s.key === 'POST /settings/listener/approve')?.body).toEqual({
			port: 9696,
			listener_id: '998',
			password: 'correct horse'
		});
	});

	it.each([
		[409, 'listener_changed'],
		[422, 'bad_body']
	])('points back to See who runs it on %i %s, and starts clear', async (status, code) => {
		answers['POST /sources/5/listener'] = { status: 200, body: { listener: PROWLARR } };
		answers['POST /settings/listener/approve'] = {
			status,
			body: { error: { code, message: 'Test the connection again.' } }
		};
		row('listener_untrusted');
		const n = await note();
		await fireEvent.click(within(n).getByRole('button', see));
		const panel = await screen.findByTestId('listener-approval');
		await fireEvent.click(within(panel).getByRole('checkbox'));
		await fireEvent.input(within(panel).getByLabelText('Your Lodestar password'), {
			target: { value: 'correct horse' }
		});
		await fireEvent.click(within(panel).getByRole('button', { name: 'Approve' }));
		await waitFor(() => expect(panel.textContent).toContain('Select See who runs it again.'));
		expect(panel.textContent).not.toContain('Test the connection');
		await fireEvent.click(within(n).getByRole('button', see));
		await waitFor(() => expect(screen.queryByText(/Select See who runs it again/)).toBeNull());
		const again = await screen.findByTestId('listener-approval');
		expect(within(again).getByRole('checkbox')).toHaveProperty('checked', false);
	});

	it('says so when there is no one program to name, or the server refuses', async () => {
		answers['POST /sources/5/listener'] = { status: 200, body: {} };
		row('listener_untrusted');
		const n = await note();
		await fireEvent.click(within(n).getByRole('button', see));
		await waitFor(() => expect(n.textContent).toContain("can't tell which program to approve"));
		expect(screen.queryByTestId('listener-approval')).toBeNull();
		answers['POST /sources/5/listener'] = {
			status: 429,
			body: { error: { code: 'tests_busy', message: 'Other connection tests are running.' } }
		};
		await fireEvent.click(within(n).getByRole('button', see));
		await waitFor(() => expect(n.textContent).toContain('Other connection tests are running.'));
	});

	it('offers nothing to approve when who listens there is unknown', async () => {
		row('listener_unverified');
		const n = await note();
		expect(n.textContent).toContain("Lodestar can't tell which program is listening");
		expect(within(n).queryByRole('button')).toBeNull();
	});

	it('waits for the restart when the saved address is not in use yet', async () => {
		row('listener_untrusted', { restart_required: true });
		const n = await note();
		expect(n.textContent).toContain("won't send its key");
		expect(within(n).queryByRole('button')).toBeNull();
	});

	it('sends a download client to Integrations, where its approval is', async () => {
		row('listener_untrusted', { endpoints: [] });
		const n = await note();
		expect(n.textContent).toContain("your download client's address");
		expect(within(n).getByRole('link').getAttribute('href')).toContain('/settings/integrations');
		expect(within(n).queryByRole('button')).toBeNull();
	});

	it('keeps the approval in its details once it gets through, to take back', async () => {
		answers['GET /settings/listeners'] = { status: 200, body: { approvals: [PROWLARR] } };
		answers['DELETE /settings/listener/9696'] = { status: 200, body: {} };
		row(null);
		expect(screen.queryByTestId('source-5-listener')).toBeNull();
		await fireEvent.click(screen.getByTestId('source-5-expand'));
		const remove = await screen.findByRole('button', { name: 'Remove approval' });
		expect((await note()).textContent).not.toContain("won't send its key");
		await fireEvent.click(remove);
		await waitFor(() =>
			expect(screen.queryByRole('button', { name: 'Remove approval' })).toBeNull()
		);
	});

	it('says nothing while it is stopped', () => {
		row('listener_untrusted', { health: { ...dht.health, running: false } });
		expect(screen.queryByTestId('source-5-listener')).toBeNull();
	});
});
