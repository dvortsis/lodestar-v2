import { readFileSync } from 'node:fs';
import { join } from 'node:path';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { components } from '$lib/api/schema';
import { setLocale } from '$lib/paraglide/runtime.js';
import { indexView } from '../form/schema';
import type { FieldSpec } from '../form/types';
import {
	clearFindIndex,
	describeValue,
	FIELD_SCREENS,
	loadFindIndex,
	matches,
	normalize,
	search,
	show,
	type FindEntry
} from './find';
import { HAND_BUILT_FIELDS, PARTS } from './find-parts';
import { INERT, screens } from './screens';

type SettingsIndex = components['schemas']['SettingsIndex'];

// B2's golden `GET /settings`, the same one the schema reader is tested on.
const GOLDEN = join(
	import.meta.dirname,
	'../../../../../../crates/lodestar/src/settings/golden/settings_index.txt'
);
const golden = (): SettingsIndex => {
	const text = readFileSync(GOLDEN, 'utf8');
	return JSON.parse(text.slice(text.indexOf('\n') + 1));
};
const view = indexView(golden());
vi.mock('../form/schema', async (original) => ({
	...(await original<typeof import('../form/schema')>()),
	loadSettingsIndex: () => Promise.resolve(view)
}));

beforeEach(() => {
	clearFindIndex();
	vi.spyOn(console, 'warn').mockImplementation(() => {});
});
afterEach(() => {
	setLocale('en', { reload: false });
	vi.restoreAllMocks();
});

const hrefs = (entries: FindEntry[]) => entries.map((e) => e.href);

describe('matching', () => {
	it('is case and accent insensitive, by word prefix', () => {
		const hay = normalize('Crawl intensity: how hard it works');
		expect(matches('CRAWL', hay)).toBe(true);
		expect(matches('inten', hay)).toBe(true);
		expect(matches('crawl hard', hay)).toBe(true);
		expect(matches('tensity', hay)).toBe(false);
		expect(matches('crawl zebra', hay)).toBe(false);
		expect(matches('', hay)).toBe(false);
		expect(matches('réseau', normalize('Reseau'))).toBe(true);
		// Full-width letters, as a Chinese keyboard types them.
		expect(matches('ＡＰＩ', normalize('API keys'))).toBe(true);
		expect(matches('api', normalize('ＡＰＩ'))).toBe(true);
	});
	it('matches Chinese as a substring, since it has no spaces to prefix by', () => {
		expect(matches('强度', normalize('爬虫强度设置'))).toBe(true);
		expect(matches('虫强', normalize('爬虫强度设置'))).toBe(true);
		expect(matches('端口', normalize('爬虫强度设置'))).toBe(false);
	});
});

describe('the index on the golden schema', () => {
	it('reaches every screen by its title', async () => {
		const entries = await loadFindIndex();
		for (const screen of screens) {
			const found = search(entries, screen.title(), 200);
			expect(hrefs(found), `${screen.id} by its title`).toContain(`/settings/${screen.id}`);
		}
	});

	it('reaches every field by its label, except the ones nothing reads yet', async () => {
		const entries = await loadFindIndex();
		const byKey = new Map(
			entries.filter((e) => e.spec).map((e) => [e.spec!.key as string, e] as const)
		);
		// Nothing offers the uTP switches, which change only what's saved (X-aud-inactive-cta).
		expect(hrefs(search(entries, 'uTP', 500)).filter((h) => h.includes('#transport.'))).toEqual([]);
		let reached = 0;
		for (const spec of view.fieldsOf(golden().sections.map((s) => s.section))) {
			const entry = byKey.get(spec.key);
			if (INERT.has(spec.key)) {
				expect(entry, `${spec.key} is inert`).toBeUndefined();
				continue;
			}
			// A section no screen shows has no entry; the Overview lists those separately.
			if (!entry) continue;
			reached++;
			expect(hrefs(search(entries, entry.label, 500)), spec.key).toContain(entry.href);
			expect(entry.href).toBe(`/settings/${entry.screen}#${spec.key}`);
		}
		expect(reached).toBeGreaterThan(40);
	});

	it('indexes fields only for screens whose form opens #field', async () => {
		const entries = await loadFindIndex();
		const placed = new Set(Object.values(HAND_BUILT_FIELDS));
		const withFields = new Set(entries.filter((e) => e.spec).map((e) => e.screen));
		const fieldScreens = new Set([...withFields].filter((id) => !placed.has(id)));
		expect(fieldScreens.size).toBeGreaterThan(3);
		for (const id of fieldScreens) {
			const screen = screens.find((s) => s.id === id)!;
			expect(
				screen.sections?.length || FIELD_SCREENS.has(id),
				`${id}'s form doesn't open #field`
			).toBeTruthy();
		}
		for (const id of ['appearance', 'updates', 'logging'])
			expect(withFields.has(id), id).toBe(false);
		// The others are shown by `show` itself, on the screens named for them.
		for (const id of placed) expect(withFields.has(id), id).toBe(true);
	});

	it.each(['en', 'zh'] as const)('reaches every part of a hand-built screen (%s)', async (lang) => {
		setLocale(lang, { reload: false });
		const entries = await loadFindIndex();
		for (const [screen, id, text] of PARTS) {
			const href = `/settings${screen && `/${screen}`}#${id}`;
			const [label, words = ''] = text().split(' | ');
			expect(hrefs(search(entries, label!, 500)), id).toContain(href);
			for (const word of words.split(' ').filter(Boolean))
				expect(hrefs(search(entries, word, 500)), `${id} by “${word}”`).toContain(href);
		}
	});

	it('finds what the visual audit could not (VA-029)', async () => {
		const entries = await loadFindIndex();
		const first = (q: string) => search(entries, q)[0]?.href;
		expect(first('theme')).toBe('/settings/appearance#ap-theme');
		expect(first('density')).toBe('/settings/appearance#ap-density');
		expect(first('shortcut')).toContain('/settings/keyboard#');
		expect(first('change password')).toBe('/settings/security#security-password');
		expect(first('backups')).toBe('/settings#start-backups');
		expect(hrefs(search(entries, 'malware'))).toContain('/settings/filters#filters-packs-h');
		expect(first('time zone')).toBe('/settings/language#preferences.time_zone');
	});

	it('finds a field by its config.toml key, its environment name and its help', async () => {
		const entries = await loadFindIndex();
		expect(hrefs(search(entries, 'dht.bind'))).toContain('/settings/network#network.dht_port');
		expect(hrefs(search(entries, 'LODESTAR_DHT_PORT'))).toContain(
			'/settings/network#network.dht_port'
		);
		expect(hrefs(search(entries, 'port'))).toContain('/settings/network#network.dht_port');
	});

	it('shows where a field lives, and Advanced when it is behind the disclosure', async () => {
		const entries = await loadFindIndex();
		const advanced = entries.find((e) => e.spec?.advanced);
		expect(advanced?.trail.split(' › ').at(-1)).toBe('Advanced');
		const plain = entries.find((e) => e.spec && !e.spec.advanced);
		expect(plain?.trail).toContain(' › ');
	});

	it('puts a label match ahead of a help match', async () => {
		const entries = await loadFindIndex();
		const found = search(entries, 'port');
		const firstHelpOnly = found.findIndex((e) => !matches('port', e.head));
		const lastLabel = found.map((e) => matches('port', e.head)).lastIndexOf(true);
		if (firstHelpOnly >= 0) expect(lastLabel).toBeLessThan(firstHelpOnly);
	});

	it('reaches a field in Chinese too', async () => {
		setLocale('zh', { reload: false });
		const entries = await loadFindIndex();
		const label = entries.find((e) => e.spec?.key === 'network.dht_port')!.label;
		expect(hrefs(search(entries, label))).toContain('/settings/network#network.dht_port');
	});

	it('holds no value: nothing but text from the schema and the messages', async () => {
		const entries = await loadFindIndex();
		for (const e of entries)
			expect(Object.keys(e).sort()).toEqual(
				[
					'screen',
					'screenTitle',
					'label',
					'trail',
					'href',
					'hay',
					'head',
					...(e.spec ? ['spec'] : [])
				].sort()
			);
	});
});

describe('what a result says of its value', () => {
	const secretSpecs = (): FieldSpec[] =>
		view
			.fieldsOf(golden().sections.map((s) => s.section))
			.filter((spec) => spec.writeOnly || spec.holdsSecret);

	it('is only Set or Not set for every field the schema marks secret or write-only', () => {
		const specs = secretSpecs();
		expect(specs.length).toBeGreaterThan(3);
		for (const spec of specs) {
			const secret = 'hunter2-the-actual-secret';
			const set = describeValue(spec, secret, 'db');
			const unset = describeValue(spec, secret, 'default');
			expect(set.value, spec.key).toBe('Set');
			expect(unset.value, spec.key).toBe('Not set');
			expect(JSON.stringify([set, unset])).not.toContain(secret);
		}
	});

	it('shows a plain value and its source', () => {
		const spec = view.spec('network.dht_port')!;
		expect(describeValue(spec, 6881, 'default')).toEqual({ value: '6,881', source: 'Default' });
		expect(describeValue(spec, 7000, 'db').source).toBe('Saved in the app');
	});
});

describe('going to a place', () => {
	/** Runs the frames `show` asks for, one call each. */
	let frames: FrameRequestCallback[] = [];
	const frame = () => frames.splice(0).forEach((run) => run(0));
	/** Where each element is in the window, by id; the page itself doesn't scroll here. */
	const at: Record<string, number> = {};
	const scrolled: string[] = [];
	const go = (id: string, signal = new AbortController().signal, within?: number) =>
		show(id, signal, within);

	beforeEach(() => {
		frames = [];
		scrolled.length = 0;
		vi.stubGlobal('requestAnimationFrame', (run: FrameRequestCallback) => frames.push(run));
		vi.stubGlobal('matchMedia', () => ({ matches: true }));
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			return { top: at[this.id] ?? 0 } as DOMRect;
		});
		HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
			if (this.id) scrolled.push(this.id);
		};
	});
	afterEach(() => {
		document.body.innerHTML = '';
		for (const id of Object.keys(at)) delete at[id];
		delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
		vi.unstubAllGlobals();
		vi.useRealTimers();
	});

	const password =
		'<section><h2 id="security-password">Change password</h2></section><input id="else" />';

	it('outlines a field once it is on the page, and clears it', () => {
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		go('network.dht_port');
		expect(frames).toHaveLength(1);
		document.body.innerHTML = '<div id="network.dht_port"><div data-control><input /></div></div>';
		frame();
		const el = document.getElementById('network.dht_port')!;
		expect(el.style.outline).toContain('2px solid');
		expect(document.activeElement).toBe(el.querySelector('input'));
		vi.advanceTimersByTime(2100);
		expect(el.style.outline).toBe('');
	});

	it('goes to a part itself: outlines its section and focuses its heading', () => {
		document.body.innerHTML = `${password}<section id="ap-illustrations"><input /></section>`;
		const [first, second] = [...document.querySelectorAll('section')];
		go('security-password');
		expect(first!.style.outline).toContain('2px solid');
		expect(document.activeElement?.id).toBe('security-password');
		// A part with no heading: its first control.
		go('ap-illustrations');
		expect(second!.style.outline).toContain('2px solid');
		expect(document.activeElement).toBe(second!.querySelector('input'));
	});

	it('goes there again when something above it loads late, and only then', () => {
		document.body.innerHTML = password;
		at['security-password'] = 300;
		go('security-password');
		expect(scrolled).toEqual(['security-password']);
		frame();
		expect(scrolled).toHaveLength(1);
		at['security-password'] = 1400;
		frame();
		expect(scrolled).toHaveLength(2);
		frame();
		expect(scrolled).toHaveLength(2);
	});

	it('stops when the person does something, moves the focus or leaves', () => {
		const moved = (stop: (person: AbortController) => void) => {
			document.body.innerHTML = password;
			at['security-password'] = 300;
			frames = [];
			scrolled.length = 0;
			history.replaceState(null, '', '#security-password');
			const person = new AbortController();
			go('security-password', person.signal);
			stop(person);
			at['security-password'] = 1400;
			frame();
			return [scrolled.length, frames.length];
		};
		expect(moved((person) => person.abort())).toEqual([1, 0]);
		expect(moved(() => document.getElementById('else')!.focus())).toEqual([1, 0]);
		expect(moved(() => history.replaceState(null, '', '#other'))).toEqual([1, 0]);
		expect(moved(() => {})).toEqual([2, 1]);
	});

	it('never takes the focus once the person did something before the place was there', () => {
		document.body.innerHTML = '<input id="else" />';
		const person = new AbortController();
		go('security-password', person.signal);
		document.getElementById('else')!.focus();
		person.abort();
		document.body.insertAdjacentHTML('beforeend', '<h2 id="security-password">Password</h2>');
		frame();
		expect(document.activeElement?.id).toBe('else');
		expect(frames).toHaveLength(0);
	});

	it('leaves any other id alone, and gives up in the end', () => {
		document.body.innerHTML = '<main id="main"><input /></main>';
		go('main');
		expect(scrolled).toEqual([]);
		expect(document.activeElement).toBe(document.body);
		frames = [];
		go('security-password', undefined, -1);
		expect(frames).toHaveLength(0);
	});
});
