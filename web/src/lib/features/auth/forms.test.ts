// Component tests: errors land on the right field or in the form alert, the 429 countdown runs
// and unlocks, the submit can't fire twice, nothing typed is echoed back, and the Legal Notice
// must be ticked at setup and at the sign-in gate.
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import { fireEvent, render, screen, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';

const nav = vi.hoisted(() => ({
	toSetup: vi.fn(),
	toLogin: vi.fn(),
	afterSignIn: vi.fn(),
	toWelcome: vi.fn(),
	toLoginFrom: vi.fn()
}));
vi.mock('./nav', () => nav);

import LoginForm from './LoginForm.svelte';
import NoticeGate from './NoticeGate.svelte';
import SetupForm from './SetupForm.svelte';
import { stubLayout } from '$lib/ui/lists/testing/layout';
import { resetNoticeCache } from './notice';
import { currentSession, logout, SIGN_IN_KEY } from './session.svelte';

const NOTICE_URL = '/api/v1/legal/notice';
const SUMMARY = 'Summary of the Legal Notice';
const NOTICE = {
	version: 2,
	summary: '- **What it does.** In short.\n- **No warranty.** As is.',
	text: '# Lodestar Legal Notice\n\n**Version 2 · 2026-11-04**\n\n## 1. Who\n- one\n- two'
};

type Reply = { status: number; body: unknown; headers?: Record<string, string> };
const ok: Reply = { status: 200, body: { ok: true } };
const fail = (status: number, code: string, headers?: Record<string, string>): Reply => ({
	status,
	body: { error: { code, message: `server says ${code}` } },
	headers
});

let replies: Reply[];
/** What `GET /legal/notice` answers, in order; then the notice. */
let notices: Reply[];
let fetchMock: ReturnType<typeof vi.fn>;
beforeEach(() => {
	vi.clearAllMocks();
	sessionStorage.clear();
	resetNoticeCache();
	replies = [];
	notices = [];
	fetchMock = vi.fn(async (url: string) => {
		const r =
			url === NOTICE_URL
				? (notices.shift() ?? { status: 200, body: NOTICE })
				: (replies.shift() ?? ok);
		return new Response(JSON.stringify(r.body), {
			status: r.status,
			headers: { 'Content-Type': 'application/json', ...r.headers }
		});
	});
	vi.stubGlobal('fetch', fetchMock);
	stubLayout(); // the notice step's bar measures itself
});
afterEach(() => {
	vi.unstubAllGlobals();
	vi.useRealTimers();
});

/** The requests besides fetching the notice. */
const calls = () => fetchMock.mock.calls.filter((c) => c[0] !== NOTICE_URL);
const sentBody = (i = 0) => JSON.parse((calls()[i] as [string, RequestInit])[1].body as string);

describe('LoginForm', () => {
	const password = () => screen.getByLabelText(/^Password/) as HTMLInputElement;
	const submit = () => screen.getByRole('button', { name: 'Sign in' });

	it('signs in and returns to next', async () => {
		render(LoginForm, { next: '/search?q=a' });
		expect(password().autocomplete).toBe('current-password');
		expect(password().type).toBe('password');
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		await waitFor(() => expect(nav.afterSignIn).toHaveBeenCalledWith('/search?q=a'));
		expect(calls()[0]![0]).toBe('/api/v1/login');
		expect(sentBody()).toEqual({ password: 'correct horse' });
	});

	it('lifts the Settings draft block a Sign out set (X-session-draft-keep)', async () => {
		sessionStorage.setItem(SIGN_IN_KEY, 'signedout');
		render(LoginForm, { next: '/settings/crawler' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		await waitFor(() => expect(nav.afterSignIn).toHaveBeenCalledWith('/settings/crawler'), {
			timeout: 10_000
		});
		expect(sessionStorage.getItem(SIGN_IN_KEY)).toBeNull();
	});

	it('asks for a password before sending anything', async () => {
		render(LoginForm, { next: '/' });
		await fireEvent.click(submit());
		expect(await screen.findByText('Enter your password.')).toBeTruthy();
		expect(password().getAttribute('aria-invalid')).toBe('true');
		expect(fetchMock).not.toHaveBeenCalled();
	});

	it('shows a wrong password on the field, focused, with no server text', async () => {
		replies = [fail(401, 'bad_password')];
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'nope nope nope' } });
		await fireEvent.click(submit());
		expect(await screen.findByText('That password is wrong. Check it and try again.')).toBeTruthy();
		await waitFor(() => expect(document.activeElement).toBe(password()));
		expect(document.body.textContent).not.toContain('server says');
		expect(document.body.textContent).not.toContain('nope nope nope');
		// Typing again clears the error.
		await fireEvent.input(password(), { target: { value: 'nope nope nopes' } });
		expect(screen.queryByText(/That password is wrong/)).toBeNull();
	});

	it('cannot double-submit: the button is aria-disabled and a second submit is dropped', async () => {
		let release!: (r: Response) => void;
		fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (release = r)));
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		await waitFor(() => expect(submit().getAttribute('aria-disabled')).toBe('true'));
		expect(submit().getAttribute('aria-busy')).toBe('true');
		await fireEvent.click(submit());
		await fireEvent.submit(submit().closest('form')!);
		expect(fetchMock).toHaveBeenCalledTimes(1);
		release(new Response('{"ok":true}', { status: 200 }));
		await waitFor(() => expect(nav.afterSignIn).toHaveBeenCalledOnce());
	});

	it('counts down a 429 from Retry-After, then unlocks', async () => {
		vi.useFakeTimers({ now: 0, toFake: ['setInterval', 'clearInterval', 'Date'] });
		replies = [fail(429, 'rate_limited', { 'Retry-After': '3' })];
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		const countdown = await screen.findByTestId('auth-countdown');
		expect(countdown.textContent).toBe('Try again in 3 s.');
		expect(countdown.getAttribute('aria-hidden')).toBe('true');
		expect(screen.getByRole('alert').textContent).toContain('Too many attempts');
		expect(submit().getAttribute('aria-disabled')).toBe('true');
		await fireEvent.click(submit());
		expect(fetchMock).toHaveBeenCalledTimes(1);
		await vi.advanceTimersByTimeAsync(1000);
		expect(screen.getByTestId('auth-countdown').textContent).toBe('Try again in 2 s.');
		await vi.advanceTimersByTimeAsync(2000);
		expect(screen.queryByTestId('auth-countdown')).toBeNull();
		expect(screen.getByText('You can try again now.')).toBeTruthy();
		expect(submit().getAttribute('aria-disabled')).toBeNull();
	});

	it('uses the server refill interval when a 429 has no Retry-After', async () => {
		vi.useFakeTimers({ now: 0, toFake: ['setInterval', 'clearInterval', 'Date'] });
		replies = [fail(429, 'rate_limited')];
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		expect((await screen.findByTestId('auth-countdown')).textContent).toBe('Try again in 12 s.');
	});

	it('goes to setup when the instance is not set up', async () => {
		replies = [fail(409, 'not_set_up')];
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		await waitFor(() => expect(nav.toSetup).toHaveBeenCalledOnce());
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('says when the server is unreachable', async () => {
		fetchMock.mockRejectedValueOnce(new TypeError('Failed to fetch'));
		render(LoginForm, { next: '/' });
		await fireEvent.input(password(), { target: { value: 'correct horse' } });
		await fireEvent.click(submit());
		expect((await screen.findByRole('alert')).textContent).toContain("Lodestar isn't responding");
	});
});

describe('SetupForm', () => {
	const tokenInput = () => screen.getByLabelText(/^Setup token/) as HTMLInputElement;
	const newPw = () => screen.getByLabelText(/^New admin password/) as HTMLInputElement;
	const confirmPw = () => screen.getByLabelText(/^Confirm password/) as HTMLInputElement;
	const create = () => screen.getByRole('button', { name: 'Create password and sign in' });

	const readBox = () => screen.getByLabelText('I have read the Legal Notice') as HTMLInputElement;
	const cont = () => screen.getByRole('button', { name: 'Continue' });
	const current = () => screen.getByRole('listitem', { current: 'step' }).textContent;

	/** The first step: the Legal Notice's summary, loaded. */
	async function toNoticeStep() {
		render(SetupForm);
		await screen.findByRole('region', { name: SUMMARY });
	}

	async function toTokenStep() {
		await toNoticeStep();
		await fireEvent.click(readBox());
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
	}

	async function toPasswordStep(token = 'first run: enter setup token ab12-cd34-ef56-7890 now') {
		await toTokenStep();
		await fireEvent.input(tokenInput(), { target: { value: token } });
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(newPw()));
	}

	async function fill(pw: string, confirm = pw) {
		await fireEvent.input(newPw(), { target: { value: pw } });
		await fireEvent.input(confirmPw(), { target: { value: confirm } });
		await fireEvent.click(create());
	}

	it("opens the help for finding the token from the start, with each platform's steps (UI review U2)", async () => {
		await toTokenStep();
		const where = screen.getByTestId('setup-token-where') as HTMLDetailsElement;
		expect(where.tagName).toBe('DETAILS');
		expect(where.open).toBe(true);
		const steps = [...where.querySelectorAll('li')].map((li) =>
			li.textContent?.replace(/\s+/g, ' ').trim()
		);
		expect(steps).toEqual([
			expect.stringMatching(/^Unraid: on the Docker tab, select the Lodestar icon, then Logs\.$/),
			expect.stringMatching(/^Docker: .* docker logs lodestar$/),
			expect.stringMatching(/^Docker Compose: .* docker compose logs lodestar$/),
			expect.stringMatching(
				/^Windows service: .*Run as administrator.* Get-Content -LiteralPath 'C:\\ProgramData\\Lodestar\\logs\\lodestar\.log' \| Select-String 'setup token' \| Select-Object -Last 1$/
			),
			expect.stringMatching(/^Windows portable ZIP: .*Start Lodestar\.cmd/),
			expect.stringMatching(
				/^Linux \(systemd\): .* sudo journalctl -u lodestar --no-pager \| grep 'setup token' \| tail -n 1$/
			)
		]);
		expect(where.textContent).toContain('Only the newest token works.');
		expect(where.textContent).toContain('Keep the token private until setup is done');
		// It stays a disclosure the reader can close, and it's open again on a later visit.
		where.open = false;
		await fireEvent.click(screen.getByRole('button', { name: 'Back' }));
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
		expect((screen.getByTestId('setup-token-where') as HTMLDetailsElement).open).toBe(true);
	});

	it('runs the happy path: notice, token, password, then /welcome', async () => {
		await toPasswordStep();
		expect(newPw().autocomplete).toBe('new-password');
		expect(confirmPw().autocomplete).toBe('new-password');
		expect(current()).toContain('3. Admin password');
		await fill('correct horse battery');
		await waitFor(() => expect(nav.toWelcome).toHaveBeenCalledOnce());
		// Continue asked about the token alone; the submit sends all three.
		expect(calls().map((c) => c[0])).toEqual(['/api/v1/setup/token', '/api/v1/setup']);
		expect(sentBody(0)).toEqual({ token: 'AB12-CD34-EF56-7890' });
		expect(sentBody(1)).toEqual({
			token: 'AB12-CD34-EF56-7890',
			password: 'correct horse battery',
			notice_version: 2
		});
	});

	it('lifts the Settings draft block a re-claim set (X-session-draft-keep)', async () => {
		sessionStorage.setItem(SIGN_IN_KEY, 'setup');
		await toPasswordStep();
		await fill('correct horse battery');
		await waitFor(() => expect(nav.toWelcome).toHaveBeenCalledOnce(), { timeout: 10_000 });
		expect(sessionStorage.getItem(SIGN_IN_KEY)).toBeNull();
	});

	it('opens on the summary, as the first step, with the full notice one click away', async () => {
		await toNoticeStep();
		expect(current()).toContain('1. Legal Notice');
		expect(screen.queryByLabelText(/^Setup token/)).toBeNull();
		const summary = screen.getByRole('region', { name: SUMMARY });
		expect(summary.querySelectorAll('li')).toHaveLength(2);
		expect(screen.queryByRole('region', { name: 'Legal Notice' })).toBeNull();
		await fireEvent.click(screen.getByRole('button', { name: 'Read the full Legal Notice' }));
		const region = screen.getByRole('region', { name: 'Legal Notice' });
		expect(region.getAttribute('tabindex')).toBe('0');
		expect(region.className).toContain('overflow-y-auto');
		// Under the step's own h2: the notice's title is h3, its sections h4.
		expect(screen.getByRole('heading', { level: 3, name: 'Lodestar Legal Notice' })).toBeTruthy();
		expect(screen.getByRole('heading', { level: 4, name: '1. Who' })).toBeTruthy();
		expect(region.querySelectorAll('li')).toHaveLength(2);
		expect(region.querySelector('strong')!.textContent).toBe('Version 2 · 2026-11-04');
		expect(readBox().checked).toBe(false);
		expect(readBox().required).toBe(true);
		// Loading on first paint doesn't steal focus.
		expect(document.activeElement).not.toBe(summary);
	});

	it('needs the checkbox before the token step', async () => {
		await toNoticeStep();
		await fireEvent.click(cont());
		expect(
			await screen.findByText('Confirm that you have read the Legal Notice to continue.')
		).toBeTruthy();
		expect(readBox().getAttribute('aria-invalid')).toBe('true');
		await waitFor(() => expect(document.activeElement).toBe(readBox()));
		expect(screen.queryByLabelText(/^Setup token/)).toBeNull();
		await fireEvent.click(readBox());
		expect(screen.queryByText(/Confirm that you have read/)).toBeNull();
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
		expect(calls()).toHaveLength(0);
	});

	it('returns to the notice, fetched again and unticked, when it changed meanwhile', async () => {
		replies = [ok, fail(409, 'notice_required')];
		notices = [
			{ status: 200, body: NOTICE },
			{ status: 200, body: { ...NOTICE, version: 3, summary: '- **Three.** New.' } }
		];
		await toPasswordStep();
		await fill('correct horse battery');
		expect(
			await screen.findByText(/The Legal Notice changed while this page was open/)
		).toBeTruthy();
		expect(await screen.findByText('Three.')).toBeTruthy();
		expect(current()).toContain('Legal Notice');
		expect(readBox().checked).toBe(false);
		await fireEvent.click(readBox());
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
		expect(tokenInput().value).toBe('AB12-CD34-EF56-7890');
		await fireEvent.click(cont());
		await waitFor(() => expect(document.activeElement).toBe(newPw()));
		await fill('correct horse battery');
		await waitFor(() => expect(nav.toWelcome).toHaveBeenCalledOnce());
		// The token was found right once; Continue didn't ask again.
		expect(calls().map((c) => c[0])).toEqual([
			'/api/v1/setup/token',
			'/api/v1/setup',
			'/api/v1/setup'
		]);
		expect(sentBody(2).notice_version).toBe(3);
	});

	it("offers a retry when the notice can't be loaded", async () => {
		notices = [fail(500, 'internal')];
		render(SetupForm);
		expect(await screen.findByText(/Couldn't load the Legal Notice/)).toBeTruthy();
		expect(cont().getAttribute('aria-disabled')).toBe('true');
		await fireEvent.click(cont());
		expect(screen.queryByLabelText(/^Setup token/)).toBeNull();
		expect(readBox().disabled).toBe(true);
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await screen.findByRole('region', { name: SUMMARY });
		expect(readBox().disabled).toBe(false);
	});

	it('refuses a malformed token without sending it', async () => {
		await toTokenStep();
		await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34' } });
		await fireEvent.click(cont());
		expect(await screen.findByText(/doesn't look like a setup token/)).toBeTruthy();
		expect(tokenInput().getAttribute('aria-invalid')).toBe('true');
		expect(document.body.textContent).not.toContain('AB12-CD34');
		expect(calls()).toHaveLength(0);
	});

	it('returns to the token step on a wrong or spent token, without echoing it', async () => {
		replies = [ok, fail(401, 'bad_token')];
		await toPasswordStep('AB12CD34EF567890');
		await fill('correct horse battery');
		expect(await screen.findByText(/That setup token doesn't match/)).toBeTruthy();
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
		expect(current()).toContain('Setup token');
		expect(document.body.textContent).not.toContain('server says');
		// The token is in the field for correcting, never in the message.
		const message = screen.getByText(/That setup token doesn't match/).textContent!;
		expect(message).not.toContain('AB12');
	});

	it('blocks a short password and a mismatch on the right field', async () => {
		await toPasswordStep();
		await fill('short');
		expect(await screen.findByText('Use at least 10 characters.')).toBeTruthy();
		expect(newPw().getAttribute('aria-invalid')).toBe('true');
		await fill('correct horse battery', 'correct horse batterz');
		expect(await screen.findByText(/The passwords don't match/)).toBeTruthy();
		expect(confirmPw().getAttribute('aria-invalid')).toBe('true');
		// Only Continue's token check was sent.
		expect(calls().map((c) => c[0])).toEqual(['/api/v1/setup/token']);
	});

	it('hints at strength without blocking', async () => {
		await toPasswordStep();
		await fireEvent.input(newPw(), { target: { value: 'aaaaaaaaaaaa' } });
		const describedBy = newPw().getAttribute('aria-describedby')!;
		expect(document.getElementById(describedBy.split(' ')[0]!)!.textContent).toContain(
			'Strength: weak'
		);
		await fill('aaaaaaaaaaaa');
		await waitFor(() => expect(nav.toWelcome).toHaveBeenCalledOnce());
	});

	it('goes to sign in when setup is already done', async () => {
		replies = [ok, fail(409, 'setup_done')];
		await toPasswordStep();
		await fill('correct horse battery');
		await waitFor(() => expect(nav.toLogin).toHaveBeenCalledOnce());
	});

	it('locks on 429 with a countdown', async () => {
		replies = [ok, fail(429, 'rate_limited', { 'Retry-After': '5' })];
		await toPasswordStep();
		vi.useFakeTimers({ now: 0, toFake: ['setInterval', 'clearInterval', 'Date'] });
		await fill('correct horse battery');
		expect((await screen.findByTestId('auth-countdown')).textContent).toBe('Try again in 5 s.');
		expect(create().getAttribute('aria-disabled')).toBe('true');
	});

	describe('the token checked on Continue (X-setup-token-boot)', () => {
		const typeToken = async (token = 'AB12-CD34-EF56-7890') => {
			await toTokenStep();
			await fireEvent.input(tokenInput(), { target: { value: token } });
			await fireEvent.click(cont());
		};

		it('says a wrong token is wrong on the token step, before any password', async () => {
			replies = [fail(401, 'bad_token')];
			await typeToken();
			expect(await screen.findByText(/That setup token doesn't match/)).toBeTruthy();
			expect(tokenInput().getAttribute('aria-invalid')).toBe('true');
			await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
			expect(current()).toContain('Setup token');
			expect(screen.queryByLabelText(/^New admin password/)).toBeNull();
			expect(calls().map((c) => c[0])).toEqual(['/api/v1/setup/token']);
			expect(sentBody()).toEqual({ token: 'AB12-CD34-EF56-7890' });
			// Nothing the server said, and never the token, in the message.
			expect(document.body.textContent).not.toContain('server says');
			expect(screen.getByText(/That setup token doesn't match/).textContent).not.toContain('AB12');
			// Corrected, it goes on.
			await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34-EF56-7891' } });
			expect(screen.queryByText(/That setup token doesn't match/)).toBeNull();
			await fireEvent.click(cont());
			await waitFor(() => expect(document.activeElement).toBe(newPw()));
			expect(sentBody(1)).toEqual({ token: 'AB12-CD34-EF56-7891' });
		});

		it('locks Continue with the countdown when the attempts are used up', async () => {
			vi.useFakeTimers({ now: 0, toFake: ['setInterval', 'clearInterval', 'Date'] });
			replies = [fail(429, 'rate_limited', { 'Retry-After': '5' })];
			await typeToken();
			expect((await screen.findByTestId('auth-countdown')).textContent).toBe('Try again in 5 s.');
			expect(cont().getAttribute('aria-disabled')).toBe('true');
			await fireEvent.click(cont());
			expect(calls()).toHaveLength(1);
			expect(screen.queryByLabelText(/^New admin password/)).toBeNull();
		});

		it('goes to sign in when the instance was claimed meanwhile', async () => {
			replies = [fail(409, 'setup_done')];
			await typeToken();
			await waitFor(() => expect(nav.toLogin).toHaveBeenCalledOnce());
		});

		it("says so when the server can't be reached, and stays", async () => {
			await toTokenStep();
			fetchMock.mockImplementationOnce(() => Promise.reject(new TypeError('offline')));
			await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34-EF56-7890' } });
			await fireEvent.click(cont());
			expect(await screen.findByText(/Lodestar isn't responding/)).toBeTruthy();
			expect(current()).toContain('Setup token');
			expect(screen.queryByLabelText(/^New admin password/)).toBeNull();
		});

		it('sends once while checking, and never twice for a token found right', async () => {
			let release!: () => void;
			await toTokenStep();
			fetchMock.mockImplementationOnce(
				() =>
					new Promise<Response>((r) => {
						release = () => r(new Response(JSON.stringify({ ok: true }), { status: 200 }));
					})
			);
			await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34-EF56-7890' } });
			await fireEvent.click(cont());
			await waitFor(() => expect(cont().getAttribute('aria-disabled')).toBe('true'));
			await fireEvent.click(cont());
			release();
			await waitFor(() => expect(document.activeElement).toBe(newPw()));
			await fireEvent.click(screen.getByRole('button', { name: 'Back' }));
			await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
			await fireEvent.click(cont());
			await waitFor(() => expect(document.activeElement).toBe(newPw()));
			expect(calls().map((c) => c[0])).toEqual(['/api/v1/setup/token']);
		});

		it('stays on the token step when the token is edited while it is checked', async () => {
			let release!: () => void;
			await toTokenStep();
			fetchMock.mockImplementationOnce(
				() =>
					new Promise<Response>((r) => {
						release = () => r(new Response(JSON.stringify({ ok: true }), { status: 200 }));
					})
			);
			await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34-EF56-7890' } });
			await fireEvent.click(cont());
			await waitFor(() => expect(cont().getAttribute('aria-disabled')).toBe('true'));
			// The field changes while the first token is being checked: that one passing proves nothing
			// about the new one, so the form stays and the new token is checked on its own Continue.
			await fireEvent.input(tokenInput(), { target: { value: 'AB12-CD34-EF56-7891' } });
			release();
			await waitFor(() => expect(cont().getAttribute('aria-disabled')).not.toBe('true'));
			// The Continue handler's last step runs after the form unlocks; let its update land.
			await tick();
			expect(current()).toContain('Setup token');
			expect(screen.queryByLabelText(/^New admin password/)).toBeNull();
			await fireEvent.click(cont());
			await waitFor(() => expect(document.activeElement).toBe(newPw()));
			expect(calls().map((c) => c[0])).toEqual(['/api/v1/setup/token', '/api/v1/setup/token']);
			expect(sentBody(1)).toEqual({ token: 'AB12-CD34-EF56-7891' });
		});
	});

	it('goes back a step at a time with Back, keeping the token and the tick', async () => {
		await toPasswordStep();
		await fireEvent.click(screen.getByRole('button', { name: 'Back' }));
		await waitFor(() => expect(document.activeElement).toBe(tokenInput()));
		expect(tokenInput().value).toBe('AB12-CD34-EF56-7890');
		await fireEvent.click(screen.getByRole('button', { name: 'Back' }));
		const region = await screen.findByRole('region', { name: SUMMARY });
		await waitFor(() => expect(document.activeElement).toBe(region));
		expect(readBox().checked).toBe(true);
		// The notice was fetched once for the whole visit.
		expect(fetchMock.mock.calls.filter((c) => c[0] === NOTICE_URL)).toHaveLength(1);
	});
});

describe('LoginForm and the Legal Notice', () => {
	it('hands over to the notice when signing in finds it pending', async () => {
		replies = [
			ok,
			{ status: 200, body: { logged_in: true, notice_required: true, setup_required: false } }
		];
		const onnotice = vi.fn();
		render(LoginForm, { next: '/search', onnotice });
		await fireEvent.input(screen.getByLabelText(/^Password/), {
			target: { value: 'correct horse' }
		});
		await fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
		await waitFor(() => expect(onnotice).toHaveBeenCalledOnce());
		expect(nav.afterSignIn).not.toHaveBeenCalled();
	});

	it('says that a sign-out was not saved, until the next sign-in', async () => {
		const said = /couldn't save that, so free up disk space and sign out other sessions/;
		replies = [fail(500, 'sign_out_not_saved'), ok];
		await logout();
		render(LoginForm, { next: '/' });
		expect(screen.getByText(said)).toBeTruthy();
		await fireEvent.input(screen.getByLabelText(/^Password/), { target: { value: 'right' } });
		await fireEvent.click(screen.getByRole('button', { name: 'Sign in' }));
		await waitFor(() => expect(screen.queryByText(said)).toBeNull());
	});

	it('takes focus when it replaced the notice, and not on first paint', async () => {
		const first = render(LoginForm, { next: '/' });
		await tick();
		expect(document.activeElement).toBe(document.body);
		first.unmount();
		render(LoginForm, { next: '/', focusOnLoad: true });
		await waitFor(() => expect(document.activeElement).toBe(screen.getByLabelText(/^Password/)));
	});
});

describe('NoticeGate', () => {
	const box = () => screen.getByLabelText('I have read the Legal Notice') as HTMLInputElement;
	const cont = () => screen.getByRole('button', { name: 'Continue' });

	it('takes focus to the notice when sign-in handed over, and not on first paint', async () => {
		const first = render(NoticeGate, { next: '/' });
		const region = await screen.findByRole('region', { name: SUMMARY });
		expect(document.activeElement).not.toBe(region);
		first.unmount();
		render(NoticeGate, { next: '/', focusOnLoad: true });
		const again = await screen.findByRole('region', { name: SUMMARY });
		await waitFor(() => expect(document.activeElement).toBe(again));
	});

	it('needs the checkbox, and sends nothing without it', async () => {
		render(NoticeGate, { next: '/' });
		await screen.findByRole('region', { name: SUMMARY });
		await fireEvent.click(cont());
		expect(
			await screen.findByText('Confirm that you have read the Legal Notice to continue.')
		).toBeTruthy();
		await waitFor(() => expect(document.activeElement).toBe(box()));
		expect(calls()).toHaveLength(0);
	});

	it('records the version it showed, then goes on to next', async () => {
		render(NoticeGate, { next: '/search?q=a' });
		expect(await screen.findByRole('region', { name: SUMMARY })).toBeTruthy();
		await fireEvent.click(box());
		await fireEvent.click(cont());
		await waitFor(() => expect(nav.afterSignIn).toHaveBeenCalledWith('/search?q=a'));
		expect(calls()[0]![0]).toBe('/api/v1/legal/accept');
		expect(sentBody()).toEqual({ version: 2 });
	});

	// The client's own 401 redirect skips `/legal/accept`, so the step answers for itself.
	it('hands back to signing in when the session has ended', async () => {
		replies = [fail(401, 'login_required')];
		const onsignedout = vi.fn();
		render(NoticeGate, { next: '/search', onsignedout });
		await screen.findByRole('region', { name: SUMMARY });
		await fireEvent.click(box());
		await fireEvent.click(cont());
		await waitFor(() => expect(onsignedout).toHaveBeenCalledOnce());
		expect(currentSession()).toBe('signed_out');
		expect(nav.afterSignIn).not.toHaveBeenCalled();
		expect(nav.toSetup).not.toHaveBeenCalled();
	});

	it('goes to setup when the instance needs it again', async () => {
		const gone = fail(401, 'login_required');
		replies = [{ ...gone, body: { ...(gone.body as object), setup_required: true } }];
		const onsignedout = vi.fn();
		render(NoticeGate, { next: '/search', onsignedout });
		await screen.findByRole('region', { name: SUMMARY });
		await fireEvent.click(box());
		await fireEvent.click(cont());
		await waitFor(() => expect(nav.toSetup).toHaveBeenCalledOnce());
		expect(currentSession()).toBe('setup_required');
		expect(onsignedout).not.toHaveBeenCalled();
		expect(screen.queryByRole('alert')).toBeNull();
	});

	it('asks for the notice again after the session ended on it', async () => {
		replies = [fail(401, 'login_required')];
		notices = [
			{ status: 200, body: NOTICE },
			{ status: 200, body: { ...NOTICE, version: 3, summary: '- **Three.** New.' } }
		];
		const onsignedout = vi.fn();
		const first = render(NoticeGate, { next: '/', onsignedout });
		await screen.findByRole('region', { name: SUMMARY });
		await fireEvent.click(box());
		await fireEvent.click(cont());
		await waitFor(() => expect(onsignedout).toHaveBeenCalledOnce());
		first.unmount();
		render(NoticeGate, { next: '/' });
		expect(await screen.findByText('Three.')).toBeTruthy();
	});

	it("opens the full text under the page's heading, one level down", async () => {
		render(NoticeGate, { next: '/' });
		await fireEvent.click(
			await screen.findByRole('button', { name: 'Read the full Legal Notice' })
		);
		expect(screen.getByRole('heading', { level: 2, name: 'Lodestar Legal Notice' })).toBeTruthy();
		expect(screen.getByRole('heading', { level: 3, name: '1. Who' })).toBeTruthy();
	});

	it.each([
		['the server fails', fail(500, 'internal')],
		['the summary is missing', { status: 200, body: { ...NOTICE, summary: undefined } }]
	])("offers a retry when the notice can't be loaded: %s", async (_, reply) => {
		notices = [reply];
		render(NoticeGate, { next: '/' });
		await screen.findByText(/Couldn't load the Legal Notice/);
		expect(box().disabled).toBe(true);
		await fireEvent.click(cont());
		expect(calls()).toHaveLength(0);
		await fireEvent.click(screen.getByRole('button', { name: 'Try again' }));
		await screen.findByRole('region', { name: SUMMARY });
		expect(box().disabled).toBe(false);
	});

	it('sends nothing before the notice has loaded', async () => {
		let release!: (r: Response) => void;
		fetchMock.mockImplementationOnce(() => new Promise<Response>((r) => (release = r)));
		render(NoticeGate, { next: '/' });
		expect(screen.getByRole('status').textContent).toContain('Loading the Legal Notice');
		expect(cont().getAttribute('aria-disabled')).toBe('true');
		await fireEvent.click(cont());
		expect(calls()).toHaveLength(0);
		release(new Response(JSON.stringify(NOTICE), { status: 200 }));
		await screen.findByRole('region', { name: SUMMARY });
	});

	it('shows the new notice when the one shown is stale', async () => {
		replies = [fail(409, 'notice_required'), ok];
		notices = [
			{ status: 200, body: NOTICE },
			{ status: 200, body: { ...NOTICE, version: 3, summary: '- **Three.** New.' } }
		];
		render(NoticeGate, { next: '/' });
		await screen.findByRole('region', { name: SUMMARY });
		await fireEvent.click(box());
		await fireEvent.click(cont());
		// Said at once, and focus goes to the new text, as in setup.
		expect((await screen.findByRole('alert')).textContent).toContain(
			'The Legal Notice changed while this page was open'
		);
		await waitFor(() =>
			expect(document.activeElement).toBe(screen.getByRole('region', { name: SUMMARY }))
		);
		expect(screen.getByText('Three.')).toBeTruthy();
		expect(box().checked).toBe(false);
		await fireEvent.click(box());
		await fireEvent.click(cont());
		await waitFor(() => expect(nav.afterSignIn).toHaveBeenCalledOnce());
		expect(sentBody(1)).toEqual({ version: 3 });
	});
});
