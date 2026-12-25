import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import {
	cleanup,
	configure,
	fireEvent,
	render,
	screen,
	waitFor,
	within
} from '@testing-library/svelte';
import { writeProgress, type StepId } from './steps';
import { lockedUpdates, wizardValues } from './testing/fixtures';
import { network, wizardServer } from './testing/server';

vi.mock('$app/paths', () => ({
	resolve: (path: string, params?: Record<string, string>) =>
		params ? path.replace(/\[(\w+)\]/g, (_, k: string) => params[k]!) : path
}));
vi.mock('$app/navigation', () => ({ beforeNavigate: () => {}, goto: vi.fn() }));
import WizardPage from './WizardPage.svelte';

vi.setConfig({ testTimeout: 30_000 });
configure({ asyncUtilTimeout: 15_000 });

let server: ReturnType<typeof wizardServer>;
const start = (step: StepId, over: Parameters<typeof wizardValues>[0] = {}) => {
	server = wizardServer(wizardValues(over));
	vi.stubGlobal('fetch', server.fetch);
	writeProgress({ step, skipped: [], done: [] });
	return render(WizardPage);
};
const patches = () => server.requests('PATCH', '/settings');
/** Waits until a button is no longer busy (its click has been handled), then returns it. */
const settled = async (name: string) => {
	const button = await screen.findByRole('button', { name });
	await waitFor(() => expect(button.getAttribute('aria-busy')).toBeNull());
	return button;
};
const heading = (name: string) => screen.findByRole('heading', { level: 2, name });

beforeEach(() => {
	sessionStorage.clear();
	vi.spyOn(console, 'warn').mockImplementation(() => {});
});
afterEach(() => {
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

describe('wizard shell', () => {
	it('shows the setup steps as done and the rest as steps, one marked current', async () => {
		start('network');
		await heading('Network check');
		const list = screen.getByTestId('wizard-progress');
		// /setup's steps (the Legal Notice first), then this list's, numbered on from them.
		const items = within(list).getAllByRole('listitem');
		expect(items.slice(0, 3).map((li) => li.textContent?.trim())).toEqual([
			'1. Legal Notice · Done',
			'2. Setup token · Done',
			'3. Admin password · Done'
		]);
		const place = screen.getByTestId('wizard-place');
		expect(place.textContent?.trim()).toBe('Step 4 of 12 · Network check');
		// The list says the same to a screen reader, which would otherwise hear it twice.
		expect(place.getAttribute('aria-hidden')).toBe('true');
		expect(screen.getByTestId('wizard-step-network').textContent).toContain('4. Network check');
		expect(screen.getByTestId('wizard-step-network').getAttribute('aria-current')).toBe('step');
		expect(screen.getByTestId('wizard-step-how').getAttribute('data-state')).toBe('later');
		// Status is icon plus text, never colour alone.
		expect(
			within(screen.getByTestId('wizard-step-network')).getByText(/Current step/)
		).toBeTruthy();
	});

	it('resumes after a reload and moves focus to each step heading', async () => {
		start('how');
		await heading('How it works');
		await screen.findByRole('button', { name: 'Continue' });
		expect(screen.queryByRole('button', { name: 'Back' })).toBeTruthy();
		await fireEvent.click(await screen.findByRole('button', { name: 'Continue' }));
		const next = await heading('Crawl intensity');
		await waitFor(() => expect(document.activeElement).toBe(next));
		expect(JSON.parse(sessionStorage.getItem('lodestar.wizard')!)).toMatchObject({
			step: 'intensity',
			done: ['how']
		});
	});

	it('has no Back on the first step and no Skip on the informational ones', async () => {
		start('network');
		await heading('Network check');
		await screen.findByRole('button', { name: 'Continue' });
		expect(screen.queryByRole('button', { name: 'Back' })).toBeNull();
		expect(screen.getByRole('button', { name: 'Skip this step' })).toBeTruthy();
		await fireEvent.click(await screen.findByRole('button', { name: 'Continue' }));
		await heading('How it works');
		await screen.findByRole('button', { name: 'Continue' });
		expect(screen.queryByRole('button', { name: 'Skip this step' })).toBeNull();
		await fireEvent.click(await screen.findByRole('button', { name: 'Back' }));
		await heading('Network check');
	});

	it('Skip sends nothing, even with an edit in the field', async () => {
		start('intensity');
		await heading('Crawl intensity');
		await fireEvent.click(await screen.findByRole('radio', { name: 'Low' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		await heading('Storage & retention');
		expect(patches()).toHaveLength(0);
		expect(server.calls.filter((c) => c.method !== 'GET')).toEqual([]);
		expect(JSON.parse(sessionStorage.getItem('lodestar.wizard')!).skipped).toEqual(['intensity']);
	});

	it('Save and continue sends one patch and moves on', async () => {
		start('intensity');
		await heading('Crawl intensity');
		await fireEvent.click(await screen.findByRole('radio', { name: 'Low' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await heading('Storage & retention');
		expect(patches().map((c) => c.body)).toEqual([
			{ crawler: { if_revision: 3, intensity: 'low' } }
		]);
	});

	it('continues without a request when nothing was changed', async () => {
		start('intensity');
		await heading('Crawl intensity');
		await screen.findByRole('radio', { name: 'Low' });
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await heading('Storage & retention');
		expect(patches()).toHaveLength(0);
	});

	it('a refused save stays on the step with the engine’s error and the server’s value', async () => {
		start('intensity');
		await heading('Crawl intensity');
		await fireEvent.click(await screen.findByRole('radio', { name: 'Low' }));
		server.next(
			'PATCH /settings',
			server.err(422, 'invalid_setting', { section: 'crawler', field: 'intensity' })
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await screen.findByTestId('error-summary');
		expect(screen.getByRole('heading', { level: 2, name: 'Crawl intensity' })).toBeTruthy();
		expect(screen.queryByRole('heading', { level: 2, name: 'Storage & retention' })).toBeNull();
		expect(JSON.parse(sessionStorage.getItem('lodestar.wizard')!).step).toBe('intensity');
		// The server still holds its own value.
		expect(server.sections.get('crawler')!.fields.intensity!.value).toBe('balanced');
	});

	it('an unreachable server also stays on the step', async () => {
		start('storage');
		await heading('Storage & retention');
		await fireEvent.click(await screen.findByRole('switch'));
		server.next('PATCH /settings', { status: 0, body: null });
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await waitFor(() => expect(patches()).toHaveLength(1));
		await settled('Save and continue');
		await screen.findByTestId('offline-text');
		expect(screen.getByRole('heading', { level: 2, name: 'Storage & retention' })).toBeTruthy();
	});
});

describe('network check step', () => {
	it('shows a reachable port with its address, and what that address is', async () => {
		start('network');
		await screen.findAllByText('Reachable');
		const address = screen.getByTestId('wizard-net-address').textContent;
		expect(address).toContain('203.0.113.9:6881');
		expect(address).toContain("your home's address, or your VPN's");
		expect(screen.queryByText('If it stays unreachable')).toBeNull();
	});

	it('leads with safety: it works either way, what others see, and a VPN as the safe choice', async () => {
		start('network');
		// UI review U4: the headline, then what others can see, before the check and its answer.
		const lead = await screen.findByTestId('wizard-net-lead');
		const see = screen.getByTestId('wizard-net-see');
		expect(lead.textContent).toContain('Lodestar works either way');
		expect(see.textContent).toContain('see your public IP address');
		expect(see.textContent).toContain('a VPN is the safe choice');
		const guide = within(see).getByRole('link', { name: /How to use a VPN/ });
		expect(guide.getAttribute('href')).toBe(
			'https://github.com/dvortsis/lodestar-v2/blob/main/docs/user/03-keep-lodestar-safe.md#33-use-a-vpn-optional'
		);
		expect(guide.getAttribute('target')).toBe('_blank');
		expect(guide.getAttribute('rel')).toBe('noopener noreferrer');
		const retest = await screen.findByRole('button', { name: 'Retest' });
		expect(lead.compareDocumentPosition(see) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
		expect(see.compareDocumentPosition(retest) & Node.DOCUMENT_POSITION_FOLLOWING).toBeTruthy();
		// A reachable port needs no help, so there's no forwarding at all.
		await screen.findAllByText('Reachable');
		expect(screen.queryByTestId('wizard-net-forward')).toBeNull();
	});

	it('explains an unreachable port: fine as it is, a VPN, and forwarding behind a closed disclosure', async () => {
		start('network');
		server.setNetwork(network({ reachable: false, reason: 'no_unsolicited_queries' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Retest' }));
		await screen.findAllByText('Not reachable yet');
		expect(screen.getByText('If it stays unreachable')).toBeTruthy();
		const items = screen
			.getByRole('heading', { level: 3, name: 'If it stays unreachable' })
			.parentElement!.querySelectorAll('li');
		expect([...items].map((li) => li.textContent)).toEqual([
			expect.stringContaining('Changing nothing on your router is the recommended choice'),
			expect.stringContaining('Behind a VPN')
		]);
		const forward = screen.getByTestId('wizard-net-forward') as HTMLDetailsElement;
		expect(forward.tagName).toBe('DETAILS');
		expect(forward.open).toBe(false);
		expect(within(forward).getByText('I know what port forwarding means').tagName).toBe('SUMMARY');
		expect(forward.textContent).toContain('forward the DHT port (UDP');
		expect(forward.textContent).toContain('open to anyone on the internet');
		expect(forward.textContent).toContain('Never forward port 8090');
	});

	it('puts the help below the buttons for an unreachable answer, and removes it when Retest finds it reachable', async () => {
		start('network');
		server.setNetwork(network({ reachable: false, reason: 'no_unsolicited_queries' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Retest' }));
		const help = await screen.findByRole('heading', { level: 3, name: 'If it stays unreachable' });
		const buttons = screen.getByRole('button', { name: 'Continue' });
		expect(
			buttons.compareDocumentPosition(help) & Node.DOCUMENT_POSITION_FOLLOWING,
			'help follows the buttons'
		).toBeTruthy();
		server.setNetwork(network({ reachable: true, reason: 'unsolicited_queries' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Retest' }));
		await waitFor(() => expect(screen.queryByText('If it stays unreachable')).toBeNull());
	});

	it('takes the help away when the step is left', async () => {
		start('network');
		server.setNetwork(network({ reachable: false, reason: 'no_unsolicited_queries' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Retest' }));
		await screen.findByText('If it stays unreachable');
		await fireEvent.click(screen.getByRole('button', { name: 'Continue' }));
		await heading('How it works');
		expect(screen.queryByText('If it stays unreachable')).toBeNull();
	});

	it('says plainly when Retest is rate limited', async () => {
		start('network');
		await screen.findAllByText('Reachable');
		server.setNetwork(() =>
			server.json(429, { error: { code: 'rate_limited', message: 'x' } }, { 'Retry-After': '20' })
		);
		await fireEvent.click(await screen.findByRole('button', { name: 'Retest' }));
		await waitFor(() =>
			expect(screen.getByTestId('wizard-net-limited').textContent).toContain(
				'Try again in 20 seconds'
			)
		);
	});

	it('aborts the read in flight when the step is left', async () => {
		server = wizardServer();
		server.setNetwork(network({ reachable: null, reason: 'measuring' }));
		const inner = server.fetch;
		const signals: AbortSignal[] = [];
		vi.stubGlobal('fetch', (url: string, init: RequestInit = {}) => {
			if (url.endsWith('/network/check') && init.signal) signals.push(init.signal);
			return inner(url, init);
		});
		writeProgress({ step: 'network', skipped: [], done: [] });
		render(WizardPage);
		await screen.findByText('Measuring');
		await fireEvent.click(await screen.findByRole('button', { name: 'Continue' }));
		await heading('How it works');
		expect(signals.length).toBeGreaterThan(0);
		await waitFor(() => expect(signals.every((s) => s.aborted)).toBe(true));
	});

	it('treats a turned-off DHT as final: no progress, no port-forward help', async () => {
		server = wizardServer();
		server.setNetwork(network({ reachable: null, reason: 'dht_off', measured_s: 0 }));
		vi.stubGlobal('fetch', server.fetch);
		writeProgress({ step: 'network', skipped: [], done: [] });
		render(WizardPage);
		await screen.findByText('The DHT is off');
		expect(screen.queryByTestId('wizard-net-progress')).toBeNull();
		expect(screen.queryByText('If it stays unreachable')).toBeNull();
	});
});

describe('how it works', () => {
	it('lists the four stages as text and sets the cold-start expectation', async () => {
		start('how');
		await heading('How it works');
		const items = within(await screen.findByTestId('wizard-how')).getAllByRole('listitem');
		expect(items.map((i) => i.textContent)).toEqual([
			expect.stringContaining('Listen to the DHT'),
			expect.stringContaining('Fetch metadata'),
			expect.stringContaining('Index'),
			expect.stringContaining('Search')
		]);
		const cold = screen.getByTestId('wizard-how-cold').textContent;
		expect(cold).toContain('starts looking as soon as it has joined the network');
		expect(cold).toContain('keeps growing over days and weeks');
		expect(cold).not.toMatch(/6 hours|six hours|waits|skip the wait/i);
		expect(document.querySelector('svg')?.getAttribute('aria-hidden')).toBe('true');
	});
});

describe('live counts', () => {
	it('are absent on "How it works", then stay mounted from step to step', async () => {
		start('how');
		await heading('How it works');
		await screen.findByTestId('wizard-how');
		expect(screen.queryByTestId('wizard-live')).toBeNull();
		await fireEvent.click(await screen.findByRole('button', { name: 'Continue' }));
		await heading('Crawl intensity');
		const live = await screen.findByTestId('wizard-live');
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		await waitFor(() =>
			expect(screen.getByRole('heading', { level: 2 }).textContent).not.toBe('Crawl intensity')
		);
		// The same element: the stream behind it was not closed and reopened.
		expect(screen.getByTestId('wizard-live')).toBe(live);
	});
});

describe('storage step filesystem warning', () => {
	const show = (step: StepId) => {
		writeProgress({ step, skipped: [], done: [] });
		render(WizardPage);
	};
	let systemCalls = 0;
	let release: () => void = () => {};
	const withSystem = (warning: string | null | 'fail', hold = false) => {
		systemCalls = 0;
		const gate = hold ? new Promise<void>((r) => (release = r)) : Promise.resolve();
		server = wizardServer();
		const inner = server.fetch;
		vi.stubGlobal('fetch', (url: string, init: RequestInit = {}) => {
			if (String(url).endsWith('/system')) {
				systemCalls++;
				return gate.then(() =>
					warning === 'fail'
						? Promise.resolve({
								ok: false,
								status: 500,
								statusText: '',
								headers: new Headers(),
								json: async () => ({})
							})
						: Promise.resolve({
								ok: true,
								status: 200,
								statusText: '',
								headers: new Headers(),
								json: async () => ({ data: { filesystem_warning: warning } })
							})
				);
			}
			return inner(url, init);
		});
	};

	it('shows the warning with its safe alternative, and still lets you continue', async () => {
		withSystem(
			"The data folder /data is on Unraid's user share. Map the data folder to a pool path instead, such as /mnt/cache/appdata/lodestar.",
			true
		);
		show('storage');
		await heading('Storage & retention');
		// The live region exists (empty) before the warning arrives.
		const banner = await screen.findByTestId('wizard-storage-fs');
		expect(banner.getAttribute('role')).toBe('status');
		expect(banner.textContent).toBe('');
		release();
		await waitFor(() => expect(banner.textContent).toContain('/mnt/cache/appdata/lodestar'));
		expect(banner.textContent).toContain('You can continue');
		expect(
			(await screen.findByRole('button', { name: 'Save and continue' })).hasAttribute('disabled')
		).toBe(false);
	});

	it('shows nothing when the data folder is fine or the read fails', async () => {
		for (const w of [null, 'fail'] as const) {
			withSystem(w);
			show('storage');
			await heading('Storage & retention');
			await screen.findByRole('button', { name: 'Save and continue' });
			await waitFor(() => expect(systemCalls).toBeGreaterThan(0));
			// Let the settled /system promise run its handler before asserting the region is still empty.
			await new Promise<void>((r) => queueMicrotask(r));
			expect(screen.getByTestId('wizard-storage-fs').textContent).toBe('');
			cleanup();
		}
	});
});

describe('done step', () => {
	it('says what happens next: now, the first hour, the first days, with no wait, and shows live counts', async () => {
		start('done');
		await heading('Done');
		const panel = await screen.findByRole('region', { name: 'What happens next' });
		expect(panel.getAttribute('data-testid')).toBe('wizard-next');
		const items = [...panel.querySelectorAll('li')].map((li) => li.textContent?.trim());
		expect(items).toEqual([
			expect.stringMatching(/^Now: .*The Found so far counts go up/),
			expect.stringMatching(/^In the first hour: .*expect few results/),
			expect.stringMatching(/^Over the first days: .*keeps growing for weeks/)
		]);
		expect(panel.textContent).not.toMatch(/6 hours|waits/i);
		expect(await screen.findByTestId('wizard-live')).toBeTruthy();
		expect(screen.getByTestId('wizard-live-stored').textContent).toBe('—');
		// The counts the panel points to come after it.
		expect(
			panel.compareDocumentPosition(screen.getByTestId('wizard-live')) &
				Node.DOCUMENT_POSITION_FOLLOWING
		).toBeTruthy();
	});

	it('links the import guide (UI review U7), opening in a new tab', async () => {
		start('done');
		const imp = await screen.findByTestId('wizard-next-import');
		expect(imp.textContent).toContain('bitmagnet or Magnetico');
		const link = within(imp).getByRole('link', {
			name: /^Read the import guide\s*\(opens in a new tab\)$/
		});
		expect(link.getAttribute('href')).toBe(
			'https://github.com/dvortsis/lodestar-v2/blob/main/docs/operations.md#importing-from-magnetico-or-bitmagnet'
		);
		expect(link.getAttribute('target')).toBe('_blank');
		expect(link.getAttribute('rel')).toBe('noopener noreferrer');
	});
});

describe('updates step', () => {
	it('preselects only the server’s value (Off) and says checking contacts GitHub', async () => {
		start('updates');
		await heading('Updates');
		const off = await screen.findByRole('radio', { name: 'Off' });
		await waitFor(() => expect((off as HTMLInputElement).checked).toBe(true));
		expect(
			(screen.getByRole('radio', { name: 'Check and notify' }) as HTMLInputElement).checked
		).toBe(false);
		expect(
			(screen.getByRole('radio', { name: 'Install automatically' }) as HTMLInputElement).checked
		).toBe(false);
		expect(screen.getByTestId('wizard-updates-github').textContent).toContain('GitHub');
		expect(screen.queryByRole('radio', { name: 'Container image updates' })).toBeNull();
	});

	it('saves the choice through the multi-section patch', async () => {
		start('updates');
		await fireEvent.click(await screen.findByRole('radio', { name: 'Check and notify' }));
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await heading('Done');
		expect(patches().map((c) => c.body)).toEqual([{ updates: { if_revision: 1, mode: 'notify' } }]);
	});

	it('shows a value set by the environment as locked', async () => {
		start('updates', { updates: lockedUpdates() });
		const notify = await screen.findByRole('radio', { name: 'Check and notify' });
		await waitFor(() => expect((notify as HTMLInputElement).checked).toBe(true));
		expect(notify.matches(':disabled')).toBe(true);
		expect(screen.getByTestId('wizard-updates-locked').textContent).toContain('LODESTAR_UPDATES');
	});
});

describe('restart and load failures', () => {
	it('says on Done that a saved storage field needs a restart', async () => {
		start('storage');
		await fireEvent.click(await screen.findByRole('switch'));
		server.next('PATCH /settings', (body) => {
			const sv = server.sections.get('storage')!;
			sv.revision++;
			sv.fields.archive_raw!.value = (
				body as { storage: { archive_raw: boolean } }
			).storage.archive_raw;
			return {
				status: 200,
				body: {
					sections: {
						storage: { ...structuredClone(sv), restart_required: ['archive_raw'] }
					}
				}
			};
		});
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await heading('Download client');
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		await heading('Rule packs');
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		await heading('Blocklists');
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		await heading('Updates');
		await fireEvent.click(await screen.findByRole('button', { name: 'Skip this step' }));
		expect((await screen.findByTestId('wizard-restart')).textContent).toContain('Restart');
	});

	it('does not move on, or mark done, when the settings could not be read', async () => {
		server = wizardServer();
		server.next('GET /settings/crawler', server.err(500, 'internal'));
		vi.stubGlobal('fetch', server.fetch);
		writeProgress({ step: 'intensity', skipped: [], done: [] });
		render(WizardPage);
		await heading('Crawl intensity');
		await screen.findByRole('button', { name: 'Retry' });
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await settled('Save and continue');
		expect(screen.getByRole('heading', { level: 2, name: 'Crawl intensity' })).toBeTruthy();
		expect(JSON.parse(sessionStorage.getItem('lodestar.wizard')!).done).toEqual([]);
	});

	it('the Updates step likewise stays when its setting could not be read', async () => {
		server = wizardServer();
		server.next('GET /settings/updates', server.err(500, 'internal'));
		vi.stubGlobal('fetch', server.fetch);
		writeProgress({ step: 'updates', skipped: [], done: [] });
		render(WizardPage);
		await heading('Updates');
		await screen.findByRole('button', { name: 'Retry' });
		await fireEvent.click(await screen.findByRole('button', { name: 'Save and continue' }));
		await settled('Save and continue');
		expect(screen.getByRole('heading', { level: 2, name: 'Updates' })).toBeTruthy();
		expect(JSON.parse(sessionStorage.getItem('lodestar.wizard')!).done).toEqual([]);
	});
});

describe('done', () => {
	it('links to Search and Settings, and to the screens of skipped steps', async () => {
		server = wizardServer();
		vi.stubGlobal('fetch', server.fetch);
		writeProgress({ step: 'done', skipped: ['intensity', 'updates'], done: ['network'] });
		render(WizardPage);
		await heading('Done');
		expect((await screen.findByRole('link', { name: 'Go to Search' })).getAttribute('href')).toBe(
			'/search'
		);
		expect(screen.getByRole('link', { name: 'Review settings' }).getAttribute('href')).toBe(
			'/settings'
		);
		const skipped = within(screen.getByTestId('wizard-skipped'));
		expect(skipped.getByRole('link', { name: 'Crawl intensity' }).getAttribute('href')).toBe(
			'/settings/crawler'
		);
		expect(skipped.getByRole('link', { name: 'Updates' }).getAttribute('href')).toBe(
			'/settings/updates'
		);
		expect(skipped.queryByRole('link', { name: 'Network check' })).toBeNull();
		expect(screen.queryByRole('button', { name: 'Continue' })).toBeNull();
	});
});
