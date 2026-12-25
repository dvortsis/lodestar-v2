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
	/** The frames `show` asks for: one after the page changed, none while it's idle. */
	let frames: FrameRequestCallback[] = [];
	const change = async () => {
		document.body.append(document.createElement('i'));
		await Promise.resolve();
		const asked = frames.length;
		frames.splice(0).forEach((run) => run(0));
		return asked;
	};
	/** Where each element is in the window, by id; the page itself doesn't scroll here. */
	const at: Record<string, number> = {};
	/** The page's height, which jsdom has as 0: every scroll would be at its end. */
	let height = 0;
	const scrolled: string[] = [];
	/** What was outlined, with the last frame's colour. */
	const outlined: [HTMLElement, unknown][] = [];
	const go = (id: string, signal = new AbortController().signal, within?: number) =>
		show(id, signal, within);

	beforeEach(() => {
		frames = [];
		height = 10_000;
		vi.spyOn(document.documentElement, 'scrollHeight', 'get').mockImplementation(() => height);
		scrolled.length = 0;
		outlined.length = 0;
		let n = 0;
		vi.stubGlobal('requestAnimationFrame', (run: FrameRequestCallback) => {
			frames.push(run);
			return ++n;
		});
		vi.stubGlobal('matchMedia', () => ({ matches: true }));
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			return { top: at[this.id] ?? 0 } as DOMRect;
		});
		HTMLElement.prototype.animate = function (this: HTMLElement, frames) {
			expect((frames as Keyframe[])[0]!.outline).toContain('2px solid');
			outlined.push([this, (frames as Keyframe[])[1]!.outlineColor]);
			return {} as Animation;
		};
		HTMLElement.prototype.scrollIntoView = function (this: HTMLElement) {
			if (this.id) scrolled.push(this.id);
		};
	});
	afterEach(() => {
		document.body.innerHTML = '';
		for (const id of Object.keys(at)) delete at[id];
		delete (HTMLElement.prototype as Partial<HTMLElement>).scrollIntoView;
		delete (HTMLElement.prototype as Partial<HTMLElement>).animate;
		vi.unstubAllGlobals();
	});

	const password =
		'<section><h2 id="security-password">Change password</h2></section><input id="else" />';

	it('outlines a field once it is on the page, once, still with reduced motion', async () => {
		go('network.dht_port');
		expect(frames).toHaveLength(0);
		document.body.innerHTML = '<div id="network.dht_port"><div data-control><input /></div></div>';
		await change();
		const el = document.getElementById('network.dht_port')!;
		expect(document.activeElement).toBe(el.querySelector('input'));
		at[el.id] = 90;
		await change();
		expect(outlined).toEqual([[el, undefined]]);
		// Without it, the outline fades.
		vi.stubGlobal('matchMedia', () => ({ matches: false }));
		go('network.dht_port');
		expect(outlined.at(-1)).toEqual([el, 'transparent']);
	});

	it('goes to a part itself: outlines its section and focuses its heading', () => {
		document.body.innerHTML = `${password}<section id="ap-illustrations"><input /></section>`;
		const [first, second] = [...document.querySelectorAll('section')];
		go('security-password');
		expect(outlined.at(-1)![0]).toBe(first);
		expect(document.activeElement?.id).toBe('security-password');
		// A part with no heading: its first control.
		go('ap-illustrations');
		expect(outlined.at(-1)![0]).toBe(second);
		expect(document.activeElement).toBe(second!.querySelector('input'));
	});

	it('goes there again when something above it loads late, and only then', async () => {
		document.body.innerHTML = password;
		at['security-password'] = 300;
		go('security-password');
		expect(scrolled).toEqual(['security-password']);
		await change();
		expect(scrolled).toHaveLength(1);
		at['security-password'] = 1400;
		await change();
		expect(scrolled).toHaveLength(2);
		await change();
		expect(scrolled).toHaveLength(2);
	});

	it('stops at a scroll nothing on the page made, whatever made it', async () => {
		document.body.innerHTML = password;
		at['security-password'] = 300;
		go('security-password');
		vi.stubGlobal('scrollY', 200);
		at['security-password'] = 100; // the same place on the page
		window.dispatchEvent(new Event('scroll'));
		at['security-password'] = 1400;
		expect(await change()).toBe(0);
		expect(scrolled).toHaveLength(1);
		// The browser keeping its place while something loads above is no such scroll.
		vi.stubGlobal('scrollY', 0);
		at['security-password'] = 300;
		go('security-password');
		vi.stubGlobal('scrollY', 1000);
		window.dispatchEvent(new Event('scroll'));
		expect(scrolled).toHaveLength(3);
		expect(await change()).toBe(1);
		// Both in one frame: scrolled to the top while something loaded above.
		vi.stubGlobal('scrollY', 0);
		at['security-password'] = 2000;
		window.dispatchEvent(new Event('scroll'));
		expect(scrolled).toHaveLength(3);
		expect(await change()).toBe(0);
	});

	it('stops at a scroll the other way from what loads, however short', async () => {
		document.body.innerHTML = password;
		vi.stubGlobal('scrollY', 1000);
		at['security-password'] = 300;
		go('security-password');
		vi.stubGlobal('scrollY', 900);
		at['security-password'] = 900; // 500 px further down the page
		expect(await change()).toBe(1);
		expect(scrolled).toHaveLength(1);
		expect(await change()).toBe(0);
	});

	it('goes on when a page that got shorter pulled the scroll back, not when the person scrolled to its end', async () => {
		document.body.innerHTML = password;
		vi.stubGlobal('innerHeight', 800);
		vi.stubGlobal('scrollY', 1000);
		at['security-password'] = 300;
		go('security-password');
		height = 1700; // 900 + 800: the end of the page
		vi.stubGlobal('scrollY', 900);
		at['security-password'] = 400;
		window.dispatchEvent(new Event('scroll'));
		at['security-password'] = 1400;
		expect(await change()).toBe(1);
		expect(scrolled).toHaveLength(2);
		// Scrolled down to the end.
		height = 5000;
		vi.stubGlobal('scrollY', 4200);
		at['security-password'] = 2300 - 4200;
		window.dispatchEvent(new Event('scroll'));
		at['security-password'] = 1400;
		expect(await change()).toBe(0);
		expect(scrolled).toHaveLength(2);
	});

	it('gives the focus back when what had it is drawn anew', async () => {
		document.body.innerHTML = '<div id="start-backups"><a href="/a">Set up</a></div>';
		go('start-backups');
		expect(document.activeElement?.textContent).toBe('Set up');
		document.getElementById('start-backups')!.innerHTML = '<a href="/b">Change</a>';
		expect(document.activeElement).toBe(document.body);
		await change();
		expect(document.activeElement?.textContent).toBe('Change');
		document.body.innerHTML = password;
		go('security-password');
		document.querySelector('section')!.innerHTML = '<h2 id="security-password">Again</h2>';
		await change();
		expect(document.activeElement?.textContent).toBe('Again');
	});

	it('outlines the form a heading is in', () => {
		document.body.innerHTML = '<section><form><h2 id="security-password">P</h2></form></section>';
		go('security-password');
		expect(outlined.map(([el]) => el)).toEqual([document.querySelector('form')]);
	});

	it('stops when the person does something, moves the focus or leaves', async () => {
		const moved = async (stop: (person: AbortController) => void) => {
			document.body.innerHTML = password;
			at['security-password'] = 300;
			frames = [];
			scrolled.length = 0;
			history.replaceState(null, '', '#security-password');
			const person = new AbortController();
			go('security-password', person.signal);
			stop(person);
			at['security-password'] = 1400;
			await change();
			return [scrolled.length, await change()];
		};
		expect(await moved((person) => person.abort())).toEqual([1, 0]);
		expect(await moved(() => document.getElementById('else')!.focus())).toEqual([1, 0]);
		expect(await moved(() => history.replaceState(null, '', '#other'))).toEqual([1, 0]);
		expect(await moved(() => {})).toEqual([2, 1]);
	});

	it('never takes the focus once the person did something before the place was there', async () => {
		document.body.innerHTML = '<input id="else" />';
		const person = new AbortController();
		go('security-password', person.signal);
		document.getElementById('else')!.focus();
		person.abort();
		document.body.insertAdjacentHTML('beforeend', '<h2 id="security-password">Password</h2>');
		await change();
		expect(document.activeElement?.id).toBe('else');
		expect(await change()).toBe(0);
	});

	it('leaves any other id alone, and gives up in the end', async () => {
		document.body.innerHTML = '<main id="main"><input /></main>';
		const other = new AbortController();
		go('main', other.signal);
		await change();
		expect(scrolled).toEqual([]);
		expect(document.activeElement).toBe(document.body);
		other.abort();
		await change();
		document.body.innerHTML = '';
		go('security-password', undefined, -1);
		expect(await change()).toBe(0);
	});
});
