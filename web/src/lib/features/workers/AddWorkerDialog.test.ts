// The join token is a secret: shown once, dropped on close, expiry and join, never kept elsewhere.
import { tick } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import { mockFetch } from '../filters/flows/testing/fetch';
import AddWorkerDialog from './AddWorkerDialog.svelte';
import { list, worker } from './fixtures';
import { WorkersStore } from './store.svelte';

configure({ defaultHidden: true, asyncUtilTimeout: 10_000 });
vi.setConfig({ testTimeout: 30_000 });

const TOKEN = 'lsj1SECRETTOKENVALUE';
const created = (expires_at: number) => ({
	address: 'https://192.0.2.10:7441',
	name: 'box-2',
	expires_at,
	token: TOKEN,
	commands: {
		cli: `lodestar worker ${TOKEN}`,
		cli_read: "bash -c 'read -rs T; lodestar worker'",
		compose: `services:\n  worker:\n    environment:\n      LODESTAR_TOKEN: ${TOKEN}`,
		docker_run: `docker run -e LODESTAR_TOKEN=${TOKEN} lodestar`,
		unraid: `Token: ${TOKEN}`,
		windows: `Token: ${TOKEN}`
	}
});

let net: ReturnType<typeof mockFetch>;
afterEach(() => {
	vi.unstubAllGlobals();
	vi.useRealTimers();
});

function setup(now = () => 1_000_000) {
	net = mockFetch();
	const store = new WorkersStore();
	const r = render(AddWorkerDialog, { props: { open: true, store, now } });
	return { store, ...r };
}
async function create(dlg: HTMLElement, name = 'box-2', password = 'pw') {
	await fireEvent.input(within(dlg).getByTestId('add-name'), { target: { value: name } });
	await fireEvent.input(within(dlg).getByTestId('add-password'), { target: { value: password } });
	await fireEvent.click(within(dlg).getByTestId('add-create'));
}
// Text, attributes and the live values of fields (a field's value isn't in its markup).
const tokenOnPage = () =>
	document.body.innerHTML.includes(TOKEN) ||
	[...document.querySelectorAll('input, textarea')].some((el) =>
		(el as HTMLInputElement).value.includes(TOKEN)
	);

describe('Add worker', () => {
	it('checks the name before asking the server', async () => {
		setup();
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg, 'Bad_Name');
		expect(await within(dlg).findByText(/Use 1 to 63 lowercase letters/)).toBeTruthy();
		expect(net.sent.filter((s) => s.method === 'POST')).toHaveLength(0);
	});

	it('clears the password after a refused request and says why', async () => {
		setup();
		net.error('POST /workers/tokens', 401, 'bad_password');
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		expect(await within(dlg).findByText("That password isn't right.")).toBeTruthy();
		expect((within(dlg).getByTestId('add-password') as HTMLInputElement).value).toBe('');
		net.error('POST /workers/tokens', 409, 'name_in_use');
		await create(dlg);
		expect(await within(dlg).findByText(/already uses that name/)).toBeTruthy();
	});

	it('shows the token once with each way to join, and drops it on close', async () => {
		const { rerender } = setup();
		net.on('POST /workers/tokens', { status: 201, body: created(1_000 + 900) });
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		const step = await within(dlg).findByTestId('add-token-step');
		expect((within(step).getByTestId('add-token') as HTMLInputElement).value).toBe(TOKEN);
		expect(tokenOnPage()).toBe(true);
		expect((within(step).getByTestId('add-command') as HTMLTextAreaElement).value).not.toContain(
			TOKEN
		);
		expect(text(within(step).getByTestId('add-expires'))).toBe('Expires in 15:00');
		await fireEvent.click(within(step).getByRole('radio', { name: 'Docker' }));
		expect((within(step).getByTestId('add-command') as HTMLTextAreaElement).value).toContain(
			'LODESTAR_TOKEN'
		);
		// The password went once, in the request body, and nowhere else.
		const post = net.sent.find((s) => s.method === 'POST')!;
		expect(JSON.parse(post.body!)).toEqual({ name: 'box-2', password: 'pw' });
		expect(post.url).not.toContain('pw');
		expect(document.querySelectorAll('input[type="password"]')).toHaveLength(0);
		// Closed: gone from the page; reopened: back at the first step.
		await rerender({ open: false });
		await waitFor(() => expect(tokenOnPage()).toBe(false));
		await rerender({ open: true });
		const again = await screen.findByRole('dialog', { name: 'Add a worker' });
		expect(within(again).getByTestId('add-name')).toBeTruthy();
		expect(tokenOnPage()).toBe(false);
	});

	it('drops the token when it expires', async () => {
		vi.useFakeTimers({ shouldAdvanceTime: true });
		let clock = 1_000_000;
		setup(() => clock);
		net.on('POST /workers/tokens', { status: 201, body: created(1_000 + 2) });
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		await within(dlg).findByTestId('add-token-step');
		expect(tokenOnPage()).toBe(true);
		clock += 3_000;
		await vi.advanceTimersByTimeAsync(1_000);
		expect(await within(dlg).findByText(/This join token has expired/)).toBeTruthy();
		expect(tokenOnPage()).toBe(false);
		// The footer's Close (the header's close button has no text).
		await waitFor(() => expect(document.activeElement?.textContent?.trim()).toBe('Close'));
		expect(dlg.contains(document.activeElement)).toBe(true);
	});

	it('never shows a token that arrives after the dialog closed and opened again', async () => {
		const { rerender, store } = setup();
		const make = store.createToken;
		let request: Promise<unknown> | undefined;
		store.createToken = (name, password) => (request = make(name, password));
		let answer: (r: { status: number; body: unknown }) => void = () => {};
		net.on('POST /workers/tokens', () => new Promise((resolve) => (answer = resolve)));
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		await waitFor(() => expect(net.sent.some((s) => s.method === 'POST')).toBe(true));
		await rerender({ open: false });
		await rerender({ open: true });
		const again = await screen.findByRole('dialog', { name: 'Add a worker' });
		answer({ status: 201, body: created(1_000 + 900) });
		await request;
		await tick();
		expect(within(again).getByTestId('add-name')).toBeTruthy();
		expect(within(again).queryByTestId('add-token-step')).toBeNull();
		expect(tokenOnPage()).toBe(false);
	});

	it('drops the token once the worker has joined', async () => {
		const { store } = setup();
		net.on('POST /workers/tokens', { status: 201, body: created(1_000 + 900) });
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		await within(dlg).findByTestId('add-token-step');
		store.list = list([worker(9, { name: 'box-2' })]);
		expect(await within(dlg).findByText('box-2 has joined.')).toBeTruthy();
		expect(tokenOnPage()).toBe(false);
	});

	it('never writes the token to storage or the address bar', async () => {
		const set = vi.spyOn(Storage.prototype, 'setItem');
		const before = location.href;
		setup();
		net.on('POST /workers/tokens', { status: 201, body: created(1_000 + 900) });
		const dlg = await screen.findByRole('dialog', { name: 'Add a worker' });
		await create(dlg);
		await within(dlg).findByTestId('add-token-step');
		expect(set.mock.calls.flat().join(' ')).not.toContain(TOKEN);
		expect(location.href).toBe(before);
		set.mockRestore();
	});
});

function text(el: Element) {
	return el.textContent!.replace(/\s+/g, ' ').trim();
}
