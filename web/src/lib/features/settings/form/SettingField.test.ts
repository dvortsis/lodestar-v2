import { afterEach, beforeAll, beforeEach, describe, expect, it, vi } from 'vitest';
import { configure, fireEvent, render, screen, waitFor, within } from '@testing-library/svelte';
import SettingField from './SettingField.svelte';
import { fakeServer } from './testing/fake-server';
import { dismissAll } from './dialogs';
import { loadMessages } from './messages';
import { loadControl } from './controls.svelte';
import { createSettingsForm, preloadSettingsForm, type SettingsForm } from './form.svelte';
import { spec, sv, values } from './testing/values';
import type { FieldKey, FieldSpec } from './types';
import { registerWidget } from './widgets';
import { setLocale } from '$lib/paraglide/runtime.js';
import { focusSettingField } from './focus';
import WidgetStub from './testing/WidgetStub.svelte';

vi.setConfig({ testTimeout: 30_000 });
configure({ asyncUtilTimeout: 10_000 });

const SPECS: FieldSpec[] = [
	spec('crawler.timeout_secs', {
		kind: 'integer',
		minimum: 1,
		maximum: 120,
		unit: 'seconds',
		restartRequired: true,
		config: 'fetch.timeout_secs'
	}),
	spec('crawler.intensity', { kind: 'enum', enum: ['low', 'balanced', 'aggressive'] }),
	spec('crawler.encryption', { kind: 'enum', enum: ['prefer', 'require'], widget: 'radio' }),
	spec('crawler.max_sockets', {
		kind: 'integer',
		minimum: 0,
		maximum: 4096,
		auto: 0,
		preview: true,
		unit: 'connections'
	}),
	spec('crawler.paused', { kind: 'boolean' }),
	spec('crawler.interface', { restartRequired: true, config: 'dht.interface' }),
	spec('network.dht_port', {
		kind: 'integer',
		minimum: 1,
		maximum: 65535,
		env: 'LODESTAR_DHT_PORT'
	}),
	spec('network.http_bind', { format: 'socket-addr' }),
	spec('general.data_dir', { readOnly: true }),
	spec('general.lock_num', { kind: 'integer', readOnly: true }),
	spec('general.lock_slider', {
		kind: 'integer',
		minimum: 0,
		maximum: 10,
		widget: 'slider',
		readOnly: true
	}),
	spec('general.lock_json', { kind: 'unknown', readOnly: true }),
	spec('secrets.token', { writeOnly: true }),
	spec('logging.events', { kind: 'map', widget: 'log-events' }),
	spec('logging.mystery', { kind: 'unknown' }),
	spec('logging.tags', { kind: 'string-list' }),
	spec('logging.level', { kind: 'enum', enum: ['error', 'warn', 'info', 'debug', 'trace'] }),
	spec('logging.rate', { kind: 'integer', minimum: 0, maximum: 10, widget: 'slider' })
];

const initial = () => [
	values('crawler', 3, {
		timeout_secs: sv(12, 'db'),
		intensity: sv('balanced'),
		encryption: sv('prefer'),
		max_sockets: sv(0),
		paused: sv(false),
		interface: sv('')
	}),
	values('network', 2, {
		dht_port: sv(6881, 'env', { env: 'LODESTAR_DHT_PORT', read_only: true }),
		http_bind: sv('0.0.0.0:8090', 'file')
	}),
	values('general', 1, {
		data_dir: sv('/data', 'default', { read_only: true }),
		lock_num: sv(42, 'default', { read_only: true }),
		lock_slider: sv(7, 'default', { read_only: true }),
		lock_json: sv([1, 2], 'default', { read_only: true })
	}),
	values('secrets', 1, { token: sv(null, 'db') }),
	values('logging', 1, {
		events: sv({ a: true }),
		mystery: sv([1, 2]),
		tags: sv(['x', 'x']), // a duplicate, as a hand-edited config.toml can have
		level: sv('info'),
		rate: sv(5)
	})
];

let server: ReturnType<typeof fakeServer>;
let form: SettingsForm;

// The lazily loaded dialog, menu and engine parts, loaded once up front rather than inside a
// test's timeout (`lazy.test.ts` covers loading them on demand).
beforeAll(async () => {
	await Promise.all([
		loadMessages(['crawler', 'network', 'general', 'preferences']),
		import('./ConfirmDialog.svelte'),
		import('./FieldMenu.svelte'),
		preloadSettingsForm(),
		...(['number', 'slider', 'choice', 'secret', 'chips', 'json'] as const).map((w) =>
			loadControl(w)
		)
	]);
});

beforeEach(async () => {
	vi.spyOn(console, 'warn').mockImplementation(() => {});
	sessionStorage.clear();
	server = fakeServer(initial());
	vi.stubGlobal('fetch', server.fetch);
	form = createSettingsForm({ id: 'field-test', fields: SPECS, href: (k) => `/settings/x#${k}` });
	await waitFor(() => expect(form.status).toBe('ready'));
});

afterEach(() => {
	dismissAll();
	form.destroy();
	vi.unstubAllGlobals();
	vi.restoreAllMocks();
});

const show = (key: FieldKey) => render(SettingField, { form, key });
const root = (key: FieldKey) => document.getElementById(key)!;

describe('SettingField', () => {
	it('labels the control, puts the unit inside it and links help', () => {
		show('crawler.timeout_secs');
		const input = screen.getByLabelText('Fetch timeout') as HTMLInputElement;
		expect(input.value).toBe('12');
		expect(within(root('crawler.timeout_secs')).getByText('seconds')).toBeTruthy();
		const described = input.getAttribute('aria-describedby')!.split(' ');
		expect(described.map((id) => document.getElementById(id)?.textContent)).toContain('seconds');
	});

	it('adds a set note to the help only while the field holds a value, read with the control', async () => {
		show('crawler.interface');
		const input = screen.getByLabelText('VPN interface');
		const described = () =>
			input
				.getAttribute('aria-describedby')!
				.split(' ')
				.map((id) => document.getElementById(id)?.textContent ?? '')
				.join(' ');
		const note = "The torrent cache, other sources and notifications don't use this";
		expect(described()).toContain('Limit crawling to one network interface');
		expect(described()).not.toContain(note);
		form.set('crawler.interface', 'wg0');
		await waitFor(() => expect(described()).toContain(note));
		form.set('crawler.interface', '');
		await waitFor(() => expect(described()).not.toContain(note));
	});

	it('anchors the field for #section.field deep links', () => {
		show('crawler.timeout_secs');
		expect(root('crawler.timeout_secs').dataset.field).toBe('crawler.timeout_secs');
	});

	it('shows an error inline with aria-invalid, after blur', async () => {
		show('crawler.timeout_secs');
		const input = screen.getByLabelText('Fetch timeout');
		await fireEvent.input(input, { target: { value: '500' } });
		await fireEvent.blur(input);
		expect(input.getAttribute('aria-invalid')).toBe('true');
		const ids = input.getAttribute('aria-describedby')!.split(' ');
		const texts = ids.map((id) => document.getElementById(id)?.textContent ?? '').join(' ');
		expect(texts).toContain('Must be between 1 and 120 seconds.');
	});

	it('marks a changed value with an accessible dot', () => {
		show('crawler.timeout_secs');
		expect(
			within(root('crawler.timeout_secs')).getByRole('img', { name: 'Changed from default' })
		).toBeTruthy();
		show('crawler.intensity');
		expect(within(root('crawler.intensity')).queryByRole('img')).toBeNull();
	});

	it('shows each status line where it applies', () => {
		show('crawler.timeout_secs');
		expect(within(root('crawler.timeout_secs')).getByText('Applies after restart')).toBeTruthy();
		show('network.dht_port');
		const env = within(root('network.dht_port')).getByTestId('status-env');
		expect(env.textContent).toContain('Set by LODESTAR_DHT_PORT');
		expect(env.textContent).toContain('container template');
		expect(within(env).getByRole('button', { name: 'Copy LODESTAR_DHT_PORT' })).toBeTruthy();
		expect((screen.getByLabelText('DHT port') as HTMLInputElement).readOnly).toBe(true);
		show('general.data_dir');
		const ro = within(root('general.data_dir')).getByTestId('status-read-only');
		expect(
			within(ro).getByRole('button', { name: 'Copy the value of Data directory' })
		).toBeTruthy();
		show('network.http_bind');
		expect(within(root('network.http_bind')).getByTestId('status-file').textContent).toContain(
			'From config.toml'
		);
	});

	it('copies the variable name', async () => {
		const writeText = vi.fn(async () => {});
		vi.stubGlobal('navigator', { ...navigator, clipboard: { writeText } });
		show('network.dht_port');
		await fireEvent.click(screen.getByRole('button', { name: 'Copy LODESTAR_DHT_PORT' }));
		expect(writeText).toHaveBeenCalledWith('LODESTAR_DHT_PORT');
	});

	it('leaves focus on the menu itself after a pointer open', async () => {
		show('crawler.timeout_secs');
		const more = screen.getByRole('button', { name: 'Options for Fetch timeout' });
		// A pointer click has `detail` 1: Bits UI's default focus stays on the menu.
		await fireEvent.click(more, { detail: 1 });
		const first = (await screen.findAllByRole('menuitem'))[0]!;
		const menu = document.querySelector('[role="menu"]')!;
		await waitFor(() => expect(menu.contains(document.activeElement)).toBe(true));
		expect(document.activeElement).not.toBe(first);
	});

	it('does not carry a keyboard open over to a later pointer open', async () => {
		show('crawler.timeout_secs');
		const more = screen.getByRole('button', { name: 'Options for Fetch timeout' });
		await fireEvent.click(more, { detail: 0 });
		await waitFor(() => expect(document.activeElement).toBe(screen.getAllByRole('menuitem')[0]));
		await fireEvent.keyDown(document.activeElement!, { key: 'Escape' });
		await waitFor(() => expect(screen.queryByRole('menu')).toBeNull());
		// The menu's own trigger has replaced the placeholder button by now.
		const trigger = screen.getByRole('button', { name: 'Options for Fetch timeout' });
		await fireEvent.pointerDown(trigger);
		await fireEvent.click(trigger, { detail: 1 });
		const first = (await screen.findAllByRole('menuitem'))[0]!;
		const menu = document.querySelector('[role="menu"]')!;
		await waitFor(() => expect(menu.contains(document.activeElement)).toBe(true));
		expect(document.activeElement).not.toBe(first);
	});

	it('focuses the first menu item on a keyboard open (a click with detail 0)', async () => {
		show('crawler.timeout_secs');
		await fireEvent.click(screen.getByRole('button', { name: 'Options for Fetch timeout' }), {
			detail: 0
		});
		const items = await screen.findAllByRole('menuitem');
		await waitFor(() => expect(document.activeElement).toBe(items[0]));
	});

	it('offers Reset only for a value saved in the app, and shows the keys', async () => {
		show('crawler.timeout_secs');
		await fireEvent.click(screen.getByRole('button', { name: 'Options for Fetch timeout' }));
		const items = await screen.findAllByRole('menuitem');
		expect(items.map((i) => i.textContent?.trim())).toEqual([
			'Reset to default',
			'Copy link to this setting',
			'Show config.toml key and variable'
		]);
		await fireEvent.click(items[0]!);
		await waitFor(() => expect(form.field('crawler.timeout_secs').pendingReset).toBe(true));
		expect(screen.getByText('Goes back to the default when you save.')).toBeTruthy();
	});

	it('shows a locked text value as a readonly input in the text colour, not a disabled one', () => {
		show('general.data_dir');
		const input = screen.getByDisplayValue('/data') as HTMLInputElement;
		expect(input.readOnly).toBe(true);
		expect(input.disabled).toBe(false);
		expect(input.classList.contains('text-base-content')).toBe(true);
	});

	it('shows locked number, slider and JSON values as readonly, readable fields', () => {
		show('general.lock_num');
		const num = within(root('general.lock_num')).getByRole('textbox') as HTMLInputElement;
		expect(num.readOnly).toBe(true);
		expect(num.disabled).toBe(false);
		expect(num.classList.contains('text-base-content')).toBe(true);

		show('general.lock_slider');
		const box = root('general.lock_slider');
		// The slider is replaced by its value as text.
		expect(within(box).queryByRole('slider')).toBeNull();
		const shown = within(box).getByRole('textbox') as HTMLInputElement;
		expect(shown.value).toBe('7');
		expect(shown.readOnly).toBe(true);

		show('general.lock_json');
		const json = within(root('general.lock_json')).getByRole('textbox') as HTMLTextAreaElement;
		expect(json.readOnly).toBe(true);
		expect(json.disabled).toBe(false);
		expect(json.classList.contains('text-base-content')).toBe(true);
	});

	it('hides Reset for a default, file or locked value', async () => {
		show('network.http_bind');
		await fireEvent.click(screen.getByRole('button', { name: 'Options for Web address' }));
		const items = await screen.findAllByRole('menuitem');
		expect(items.map((i) => i.textContent?.trim())).toEqual(['Copy link to this setting']);
	});

	it('copies the absolute link to the field from the menu, once', async () => {
		const writeText = vi.fn<(text: string) => Promise<void>>(async () => {});
		vi.stubGlobal('navigator', { clipboard: { writeText } });
		show('crawler.timeout_secs');
		await fireEvent.click(screen.getByRole('button', { name: 'Options for Fetch timeout' }));
		await fireEvent.click(
			await screen.findByRole('menuitem', { name: 'Copy link to this setting' })
		);
		// Straight after the click, no wait: Safari only allows the write during the click itself.
		expect(writeText).toHaveBeenCalledTimes(1);
		expect(writeText).toHaveBeenCalledWith(
			new URL(form.href('crawler.timeout_secs'), location.href).href
		);
		expect(writeText.mock.calls[0]![0]).toBe(`${location.origin}/settings/x#crawler.timeout_secs`);
	});

	it('shows config.toml key and variable on request', async () => {
		show('crawler.timeout_secs');
		await fireEvent.click(screen.getByRole('button', { name: 'Options for Fetch timeout' }));
		await fireEvent.click(await screen.findByRole('menuitem', { name: /Show config.toml/ }));
		expect((await screen.findByTestId('field-keys')).textContent).toContain('fetch.timeout_secs');
	});

	it('switches Automatic on and off, showing the effective value', async () => {
		server.onPreview(() => ({
			status: 200,
			body: {
				sections: {
					crawler: {
						revision: 3,
						fields: {
							max_sockets: {
								estimates: [{ name: 'sockets', value: 400 }],
								restart_required: true,
								value: 0,
								warnings: []
							}
						}
					}
				}
			}
		}));
		show('crawler.max_sockets');
		const auto = screen.getByRole('switch', { name: /Automatic/ }) as HTMLInputElement;
		expect(auto.checked).toBe(true);
		expect(within(root('crawler.max_sockets')).queryByRole('textbox')).toBeNull(); // the switch is the control
		await waitFor(() =>
			expect(screen.getByTestId('automatic-value').textContent).toContain('Automatic · 400')
		);
		await fireEvent.click(auto);
		const input = (await within(root('crawler.max_sockets')).findByRole(
			'textbox'
		)) as HTMLInputElement;
		expect(input.value).toBe('400');
		expect(form.field('crawler.max_sockets').value).toBe(400);
		await fireEvent.click(auto);
		expect(form.field('crawler.max_sockets').dirty).toBe(false);
	});

	it('turns Automatic off with an empty, invalid input when there’s no estimate', async () => {
		show('crawler.max_sockets');
		await fireEvent.click(screen.getByRole('switch', { name: /Automatic/ }));
		const input = (await within(root('crawler.max_sockets')).findByRole(
			'textbox'
		)) as HTMLInputElement;
		expect(input.value).toBe('');
		form.blur('crawler.max_sockets');
		await waitFor(() => expect(input.getAttribute('aria-invalid')).toBe('true'));
	});

	it('shows a secret as Set, with Replace and Remove', async () => {
		show('secrets.token');
		const r = root('secrets.token');
		expect(within(r).getByTestId('secret-status').textContent).toContain('Set');
		expect(r.querySelector('input')).toBeNull(); // never pre-filled, never shown
		await fireEvent.click(within(r).getByRole('button', { name: 'Replace' }));
		const input = r.querySelector('input')!;
		expect(input.type).toBe('password');
		expect(input.autocomplete).toBe('new-password');
		expect(input.value).toBe('');
		await fireEvent.input(input, { target: { value: 'hunter2' } });
		expect(form.dirtyCount).toBe(1);
		expect(within(r).getByRole('button', { name: 'Remove' })).toBeTruthy();
	});

	it('removes a secret only after its confirmation, focused on Cancel', async () => {
		show('secrets.token');
		await fireEvent.click(within(root('secrets.token')).getByRole('button', { name: 'Remove' }));
		const dialog = await screen.findByRole('dialog');
		expect(within(dialog).getByText(/can't be undone/)).toBeTruthy();
		await waitFor(() => expect(document.activeElement?.textContent?.trim()).toBe('Cancel'));
		await fireEvent.click(within(dialog).getByRole('button', { name: 'Cancel' }));
		await waitFor(() => expect(screen.queryByRole('dialog')).toBeNull());
		expect(server.requests('PATCH', '/settings')).toHaveLength(0);
		await fireEvent.click(within(root('secrets.token')).getByRole('button', { name: 'Remove' }));
		const again = await screen.findByRole('dialog');
		await fireEvent.click(within(again).getByRole('button', { name: 'Remove' }));
		await waitFor(() => expect(server.requests('PATCH', '/settings')).toHaveLength(1));
		expect(server.requests('PATCH', '/settings')[0]!.body).toEqual({
			secrets: { if_revision: 1, token: null }
		});
	});

	it('shows a conflict with Keep mine and Use theirs', async () => {
		show('crawler.intensity');
		form.set('crawler.intensity', 'low');
		server.change('crawler', { intensity: { value: 'aggressive', source: 'db' } });
		await form.save();
		const c = await screen.findByTestId('conflict');
		expect(c.textContent).toContain('Changed elsewhere to Aggressive');
		await fireEvent.click(within(c).getByRole('button', { name: 'Use theirs' }));
		expect(form.conflicts).toEqual([]);
		expect(form.field('crawler.intensity').value).toBe('aggressive');
	});

	it('keeps mine on Keep mine', async () => {
		show('crawler.intensity');
		form.set('crawler.intensity', 'low');
		server.change('crawler', { intensity: { value: 'aggressive', source: 'db' } });
		await form.save();
		await fireEvent.click(await screen.findByRole('button', { name: 'Keep mine' }));
		expect(form.field('crawler.intensity')).toMatchObject({ value: 'low', dirty: true });
	});

	it('renders segmented, radio, toggle, chips and the JSON fallback', async () => {
		show('crawler.intensity');
		const seg = screen.getByRole('radiogroup', { name: 'Crawl intensity' });
		await fireEvent.click(within(seg).getByRole('radio', { name: 'Low' }));
		expect(form.field('crawler.intensity').value).toBe('low');

		show('crawler.encryption');
		await fireEvent.click(screen.getByRole('radio', { name: 'Require encryption' }));
		expect(form.field('crawler.encryption').value).toBe('require');

		show('crawler.paused');
		await fireEvent.click(screen.getByRole('switch', { name: 'Pause crawling' }));
		expect(form.field('crawler.paused').value).toBe(true);

		show('logging.tags');
		const tags = root('logging.tags');
		const add = within(tags).getByRole('textbox');
		await fireEvent.input(add, { target: { value: 'y' } });
		await fireEvent.click(within(tags).getByRole('button', { name: 'Add' }));
		expect(form.field('logging.tags').value).toEqual(['x', 'x', 'y']);
		await fireEvent.click(within(tags).getAllByRole('button', { name: 'Remove x' })[0]!);
		expect(form.field('logging.tags').value).toEqual(['x', 'y']);

		show('logging.mystery');
		const json = within(root('logging.mystery')).getByRole('textbox') as HTMLTextAreaElement;
		expect(JSON.parse(json.value)).toEqual([1, 2]);
		await fireEvent.input(json, { target: { value: '[1, ' } });
		expect(within(root('logging.mystery')).getByText(/isn't valid JSON/)).toBeTruthy();
		await fireEvent.input(json, { target: { value: '[3]' } });
		expect(form.field('logging.mystery').value).toEqual([3]);
	});

	it('renders a registered widget with the form, key and control props', () => {
		const off = registerWidget('log-events', WidgetStub);
		show('logging.events');
		const stub = within(root('logging.events')).getByTestId('widget-stub');
		expect(stub.dataset.key).toBe('logging.events');
		expect(stub.id).toBeTruthy();
		off();
	});

	it('says Saved, then Saved · applies after restart', async () => {
		show('crawler.intensity');
		show('crawler.timeout_secs');
		server.next('PATCH /settings', () => ({
			status: 200,
			body: {
				sections: {
					crawler: values(
						'crawler',
						4,
						{
							timeout_secs: sv(30, 'db'),
							intensity: sv('low', 'db'),
							encryption: sv('prefer'),
							max_sockets: sv(0),
							paused: sv(false)
						},
						['timeout_secs']
					)
				}
			}
		}));
		form.set('crawler.intensity', 'low');
		form.set('crawler.timeout_secs', 30);
		await form.save();
		await waitFor(() =>
			expect(
				within(root('crawler.timeout_secs')).getByText('Saved · applies after restart')
			).toBeTruthy()
		);
		expect(within(root('crawler.intensity')).getByText('Saved')).toBeTruthy();
	});

	const described = (el: Element) =>
		(el.getAttribute('aria-describedby') ?? '')
			.split(' ')
			.map((id) => document.getElementById(id)?.textContent ?? '')
			.join(' ');

	it('ties help and errors to every kind of control, and never labels nothing', async () => {
		for (const k of [
			'crawler.intensity',
			'crawler.encryption',
			'crawler.paused',
			'crawler.max_sockets',
			'logging.level'
		] as FieldKey[]) {
			show(k);
			const r = root(k);
			// No <label for> without its target.
			for (const l of r.querySelectorAll('label[for]')) {
				expect(
					document.getElementById((l as HTMLLabelElement).htmlFor),
					`${k} label`
				).not.toBeNull();
			}
		}
		// Segmented: the group carries the errors.
		server.next('PATCH /settings', {
			status: 422,
			body: {
				error: { code: 'invalid_setting', section: 'crawler', field: 'intensity', message: 'No.' }
			}
		});
		form.set('crawler.intensity', 'low');
		await form.save();
		const group = await waitFor(() => within(root('crawler.intensity')).getByRole('group'));
		expect(described(group)).toContain('No.');
		// Radio group, and the Automatic switch while on.
		form.blur('crawler.max_sockets');
		const radios = within(root('crawler.encryption')).getByRole('radiogroup');
		expect(radios.getAttribute('aria-labelledby')).toBeTruthy();
		const auto = within(root('crawler.max_sockets')).getByRole('switch');
		expect(auto.id).toBeTruthy();
		expect(auto.getAttribute('aria-describedby') ?? '').not.toBe('undefined');
	});

	it('renders a Select for many values and a Slider with its number', async () => {
		show('logging.level');
		const select = screen.getByLabelText('level') as HTMLSelectElement;
		await fireEvent.change(select, { target: { value: 'debug' } });
		expect(form.field('logging.level').value).toBe('debug');
		show('logging.rate');
		const slider = within(root('logging.rate')).getByRole('slider');
		await fireEvent.input(slider, { target: { value: '8' } });
		expect(form.field('logging.rate').value).toBe(8);
		expect(
			(within(root('logging.rate')).getByRole('textbox', { name: 'rate' }) as HTMLInputElement)
				.value
		).toBe('8');
	});

	it('lists duplicate chips without breaking', () => {
		show('logging.tags');
		expect(within(root('logging.tags')).getAllByRole('button', { name: 'Remove x' })).toHaveLength(
			2
		);
	});

	it('keeps JSON that doesn’t parse dirty and invalid, so Save can’t send the last good value', async () => {
		show('logging.mystery');
		const json = within(root('logging.mystery')).getByRole('textbox');
		await fireEvent.input(json, { target: { value: '[3]' } });
		await fireEvent.input(json, { target: { value: '[3, ' } });
		expect(form.field('logging.mystery').dirty).toBe(true);
		expect(await form.save()).toEqual({ ok: false, reason: 'invalid' });
		expect(server.requests('PATCH', '/settings')).toHaveLength(0);
		expect(form.errors).toEqual([
			{ key: 'logging.mystery', message: expect.stringMatching(/valid JSON/) }
		]);
		expect(sessionStorage.getItem('lodestar.settings.draft.v1.field-test') ?? '').not.toContain(
			'[3, '
		);
	});

	it('turns Automatic back on when Discard brings the automatic value back', async () => {
		show('crawler.max_sockets');
		const auto = () => within(root('crawler.max_sockets')).getByRole('switch') as HTMLInputElement;
		await fireEvent.click(auto());
		await within(root('crawler.max_sockets')).findByRole('textbox');
		await fireEvent.input(within(root('crawler.max_sockets')).getByRole('textbox'), {
			target: { value: '50' }
		});
		form.discard();
		await waitFor(() => expect(auto().checked).toBe(true));
		expect(within(root('crawler.max_sockets')).queryByRole('textbox')).toBeNull();
	});

	it('clears the secret input after a save attempt', async () => {
		show('secrets.token');
		const r = root('secrets.token');
		await fireEvent.click(within(r).getByRole('button', { name: 'Replace' }));
		const input = r.querySelector('input')!;
		expect(input.getAttribute('aria-label')).toBe('New value for token');
		await fireEvent.input(input, { target: { value: 'hunter2' } });
		server.next('PATCH /settings', {
			status: 500,
			body: { error: { code: 'internal', message: 'x' } }
		});
		await form.save();
		await waitFor(() => expect(r.querySelector('input')!.value).toBe(''));
	});

	it('offers instant mode’s inline Changed · Undo', async () => {
		const inst = createSettingsForm({ id: 'inst', fields: SPECS, mode: 'instant' });
		await waitFor(() => expect(inst.status).toBe('ready'));
		render(SettingField, { form: inst, key: 'crawler.paused' });
		await fireEvent.click(screen.getAllByRole('switch', { name: 'Pause crawling' }).at(-1)!);
		const undo = await screen.findByRole('button', { name: 'Undo' });
		expect(undo.closest('span')!.textContent).toContain('Changed.');
		await fireEvent.click(undo);
		await waitFor(() => expect(server.requests('PATCH', '/settings')).toHaveLength(2));
		inst.destroy();
	});

	// UI review P4: a switch carries its own label, so it takes the label row's place.
	it('puts a switch, its changed dot and the menu on one row, with no empty label row', async () => {
		server.sections.get('crawler')!.fields.paused = sv(true, 'db');
		await form.resync();
		show('crawler.paused');
		const r = root('crawler.paused');
		const sw = within(r).getByRole('switch', { name: 'Pause crawling' });
		const areas = r.querySelectorAll('[data-control]');
		expect(areas).toHaveLength(1);
		expect(areas[0]!.contains(sw)).toBe(true);
		const row = areas[0]!.parentElement!;
		expect(row.contains(r.querySelector('[aria-haspopup="menu"]'))).toBe(true);
		expect(areas[0]!.contains(within(r).getByRole('img', { name: 'Changed from default' }))).toBe(
			true
		);
		// No other label: the switch's own is the field's only one, and the help is read with it.
		expect(r.querySelectorAll('label')).toHaveLength(1);
		expect(r.querySelector('[id$="-label"]')).toBeNull();
		const help = sw.getAttribute('aria-describedby')!;
		expect(document.getElementById(help)?.textContent).toBeTruthy();
		await fireEvent.click(sw);
		expect(form.field('crawler.paused').value).toBe(false);
		await fireEvent.blur(sw);
	});

	it('focuses a switch from a link to it, and a locked one not at all', async () => {
		const { unmount } = show('crawler.paused');
		focusSettingField('crawler.paused');
		expect(document.activeElement).toBe(screen.getByRole('switch', { name: 'Pause crawling' }));
		unmount();
		(document.activeElement as HTMLElement | null)?.blur();
		server.sections.get('crawler')!.fields.paused = sv(false, 'env', {
			env: 'LODESTAR_PAUSED',
			read_only: true
		});
		await form.resync();
		show('crawler.paused');
		expect(screen.getByRole('switch', { name: 'Pause crawling' })).toHaveProperty('disabled', true);
		focusSettingField('crawler.paused');
		// Never the header's options menu, which shares the switch's row.
		expect(document.activeElement).toBe(document.body);
	});

	it('labels a locked chip list without pointing at a missing input', async () => {
		server.sections.get('logging')!.fields.tags = sv(['x'], 'env', {
			env: 'LODESTAR_TAGS',
			read_only: true
		});
		await form.resync();
		show('logging.tags');
		const r = root('logging.tags');
		expect(r.querySelector('input')).toBeNull();
		expect(r.querySelector('label[for]')).toBeNull();
	});

	describe('the note on a field whose edit was dropped', () => {
		const VAR = 'LODESTAR_NOTE_TEST';
		const NOTE = new RegExp(`change was dropped: ${VAR}`);

		// An edit, then the server locks the field: the merge drops the edit and words the note.
		async function lockWithNote(key: FieldKey, mine: unknown, theirs: unknown, note = NOTE) {
			form.set(key, mine);
			const [section, name] = key.split('.') as [string, string];
			server.sections.get(section)!.fields[name] = sv(theirs, 'env', { env: VAR, read_only: true });
			await form.resync();
			await waitFor(() => expect(form.field(key).note).toMatch(note));
		}

		// Every id any element of the field points at names an element.
		function expectNoDangling(key: FieldKey) {
			const r = root(key);
			const refs = [...r.querySelectorAll('[aria-describedby], [aria-labelledby]')].flatMap((el) =>
				['aria-describedby', 'aria-labelledby'].flatMap((a) =>
					(el.getAttribute(a) ?? '').split(' ').filter(Boolean)
				)
			);
			for (const id of refs) expect(document.getElementById(id), `${key}: #${id}`).not.toBeNull();
		}

		// The note shows in the field's help, after the rest of it: the help's element ends with it.
		function noteEl(key: FieldKey, note = NOTE) {
			const el = within(root(key)).getByText(note);
			expect(el.id).toMatch(/-help$/);
			expect(el.textContent!.endsWith(form.field(key).note!)).toBe(true);
			return el;
		}

		async function expectReadWith(key: FieldKey, control: () => HTMLElement, note = NOTE) {
			await waitFor(() => expect(described(control())).toMatch(note));
			const ids = control().getAttribute('aria-describedby')!.split(' ');
			expect(ids).toContain(noteEl(key, note).id);
			expect(new Set(ids).size).toBe(ids.length);
			expectNoDangling(key);
		}

		it.each([
			[
				'a text input',
				'crawler.interface',
				'wg0',
				'eth0',
				() => screen.getByLabelText('VPN interface')
			],
			[
				'a number input',
				'crawler.timeout_secs',
				30,
				20,
				() => screen.getByLabelText('Fetch timeout')
			],
			[
				'a number with Automatic off',
				'crawler.max_sockets',
				5,
				10,
				() => root('crawler.max_sockets').querySelector<HTMLElement>('input:not([role="switch"])')!
			],
			[
				'the Automatic switch while on',
				'crawler.max_sockets',
				5,
				0,
				() => within(root('crawler.max_sockets')).getByRole('switch')
			],
			[
				'a select',
				'logging.level',
				'debug',
				'warn',
				() => within(root('logging.level')).getByRole('combobox')
			],
			[
				'a segmented control',
				'crawler.intensity',
				'low',
				'aggressive',
				() => within(root('crawler.intensity')).getByRole('group')
			],
			[
				'a radio group',
				'crawler.encryption',
				'require',
				'prefer',
				() => within(root('crawler.encryption')).getByRole('radiogroup')
			],
			[
				'a switch',
				'crawler.paused',
				true,
				false,
				() => screen.getByRole('switch', { name: 'Pause crawling' })
			],
			[
				'a slider’s number',
				'logging.rate',
				8,
				3,
				() => within(root('logging.rate')).getByRole('textbox', { name: 'rate' })
			],
			[
				'the JSON fallback',
				'logging.mystery',
				[3],
				[4],
				() => within(root('logging.mystery')).getByRole('textbox')
			]
		] as [string, FieldKey, unknown, unknown, () => HTMLElement][])(
			'reads the note with %s',
			async (_kind, key, mine, theirs, control) => {
				show(key);
				expect(within(root(key)).queryByText(NOTE)).toBeNull();
				await lockWithNote(key, mine, theirs);
				await expectReadWith(key, control);
			}
		);

		it('reads the note with a registered widget', async () => {
			const { default: Channels } = await import('../screens2/ChannelsWidget.svelte');
			const off = registerWidget('log-events', Channels);
			try {
				show('logging.events');
				await lockWithNote('logging.events', { a: false }, { b: true });
				await expectReadWith('logging.events', () =>
					within(root('logging.events')).getByRole('group')
				);
			} finally {
				off();
			}
		});

		it('reads the note with a chip list’s input once it’s unlocked, and points at nothing while it has none', async () => {
			show('logging.tags');
			await lockWithNote('logging.tags', ['y'], ['z']);
			// Locked: no input to describe, and nothing points at a missing one.
			expect(root('logging.tags').querySelector('input')).toBeNull();
			expect(noteEl('logging.tags')).toBeTruthy();
			expectNoDangling('logging.tags');
			// Unlocked again, the note stays (the merge keeps it, worded without a variable now) and
			// the new input reads it.
			server.sections.get('logging')!.fields.tags = sv(['z'], 'db');
			await form.resync();
			await expectReadWith(
				'logging.tags',
				() => within(root('logging.tags')).getByRole('textbox'),
				/Your change was dropped/
			);
		});

		it('shows a locked secret’s note with nothing pointing at a missing input', async () => {
			show('secrets.token');
			await lockWithNote('secrets.token', 'hunter2', null);
			expect(root('secrets.token').querySelector('input')).toBeNull();
			expect(noteEl('secrets.token')).toBeTruthy();
			expectNoDangling('secrets.token');
		});

		it('reads the help, then the note, then the error, each id once', async () => {
			show('crawler.timeout_secs');
			server.change('crawler', { timeout_secs: { source: 'env', env: VAR, read_only: true } });
			form.set('crawler.timeout_secs', 30);
			expect(await form.save()).toMatchObject({ ok: false, reason: 'refused' });
			const input = screen.getByLabelText('Fetch timeout');
			await waitFor(() => expect(described(input)).toMatch(NOTE));
			const f = form.field('crawler.timeout_secs');
			const ids = input.getAttribute('aria-describedby')!.split(' ');
			const field = ids.filter((id) => /-(help|error|note)$/.test(id));
			expect(field.map((id) => id.replace(/^.*-/, ''))).toEqual(['help', 'error']);
			// The help's own words, a space, then the note, in one element; the error after it.
			expect(document.getElementById(field[0]!)!.textContent).toBe(
				`Maximum time allowed for a metadata fetch. ${f.note}`
			);
			expect(document.getElementById(field[1]!)!.textContent).toContain(f.error!);
			expect(
				document
					.getElementById(field[0]!)!
					.compareDocumentPosition(document.getElementById(field[1]!)!) &
					Node.DOCUMENT_POSITION_FOLLOWING
			).toBeTruthy();
			expectNoDangling('crawler.timeout_secs');
		});

		it('puts the set note before the note, each after a space', async () => {
			show('crawler.interface');
			await lockWithNote('crawler.interface', 'wg0', 'eth0');
			const input = screen.getByLabelText('VPN interface');
			await waitFor(() => expect(described(input)).toMatch(NOTE));
			const help = noteEl('crawler.interface').textContent!;
			expect(help).toMatch(
				/^Limit crawling to one network interface[^]*any connection\. The torrent cache, other sources and notifications don't use this[^]*interface's address instead\. Your change was dropped: LODESTAR_NOTE_TEST now sets this setting\.$/
			);
		});

		it('joins the note to zh help with no space after the full stop', async () => {
			setLocale('zh', { reload: false });
			try {
				show('crawler.timeout_secs');
				await lockWithNote('crawler.timeout_secs', 30, 20, new RegExp(`已被丢弃：${VAR}`));
				const input = within(root('crawler.timeout_secs')).getByRole('textbox');
				await waitFor(() => expect(described(input)).toContain(VAR));
				// The help's element; the unit (秒) is read after it, from its own.
				const help = document.getElementById(
					input.getAttribute('aria-describedby')!.split(' ')[0]!
				)!;
				expect(help.id).toMatch(/-help$/);
				expect(help.textContent).toBe(
					`元数据获取允许的最长时间。你的更改已被丢弃：${VAR} 现在设置了此项。`
				);
			} finally {
				setLocale('en', { reload: false });
			}
		});

		it('describes a control with no help or error by the note alone, and a field with no note by no note', async () => {
			show('logging.level');
			const select = () => within(root('logging.level')).getByRole('combobox');
			expect(select().getAttribute('aria-describedby')).toBeNull();
			await lockWithNote('logging.level', 'debug', 'warn');
			await waitFor(() =>
				expect(select().getAttribute('aria-describedby')).toBe(noteEl('logging.level').id)
			);
			expect(described(select())).toBe(form.field('logging.level').note);
			expectNoDangling('logging.level');
			// A field with no note shows and reads none.
			show('crawler.intensity');
			expect(within(root('crawler.intensity')).queryByText(NOTE)).toBeNull();
			expect(described(within(root('crawler.intensity')).getByRole('group'))).not.toMatch(NOTE);
		});
	});
});
