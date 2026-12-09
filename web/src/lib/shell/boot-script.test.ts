// The inline script in app.html decides whether the static English shell stays. It must agree with
// resolveLocale (lib/i18n/locale.svelte.ts): drop the shell only when the app will show another
// language. The covered-locale table in it is baked in by scripts/messages.ts.
import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { afterEach, describe, expect, it, vi } from 'vitest';
import { AUTO_LOCALE_COVERAGE, coverage } from '$lib/i18n/coverage.generated';

const html = readFileSync(resolve(process.cwd(), 'src/app.html'), 'utf8');
const script = html
	.split('<script')
	.map((part) => part.slice(part.indexOf('>') + 1, part.indexOf('</script>')))
	.find((body) => body.includes('boot-locales'))!;

function run(languages: string[], path = '/search', table?: string): boolean {
	document.body.innerHTML =
		'<div id="boot"><a data-boot-brand href="/search"></a><a data-boot-nav href="/search"></a><h1 id="boot-h1" hidden></h1></div>';
	Object.defineProperty(navigator, 'languages', { value: languages, configurable: true });
	history.replaceState(null, '', path);
	const code = table
		? script.replace(/\/\*boot-locales\*\/[^]*?\/\*end\*\//, `/*boot-locales*/${table}/*end*/`)
		: script;
	new Function(code)();
	return document.getElementById('boot') !== null;
}

afterEach(() => history.replaceState(null, '', '/'));

describe('app.html boot script', () => {
	it('bakes exactly the locales the app auto-selects', () => {
		const baked = JSON.parse(/\/\*boot-locales\*\/([^]*?)\/\*end\*\//.exec(script)![1]!);
		const expected = Object.entries(coverage)
			.filter(([locale, share]) => locale === 'en' || share >= AUTO_LOCALE_COVERAGE)
			.map(([locale]) => locale)
			.sort();
		expect(Object.keys(baked).sort()).toEqual(expected);
	});

	it('keeps the shell for English and for a language the app will not auto-select', () => {
		expect(run(['en-US'])).toBe(true);
		expect(run([])).toBe(true);
		expect(run(['zh-CN'], '/search', '{"en":1}')).toBe(true);
		expect(run(['ja', 'zh-CN'], '/search', '{"en":1}')).toBe(true);
	});

	it('drops the shell when the first covered language is not English', () => {
		const both = '{"en":1,"zh":1}';
		expect(run(['zh-CN'], '/search', both)).toBe(false);
		expect(run(['ja', 'zh-CN'], '/search', both)).toBe(false);
		expect(run(['en-US', 'zh-CN'], '/search', both)).toBe(true);
		expect(run(['zh-Hans-CN'], '/search', both)).toBe(false);
	});

	it('drops the shell on the sign-in screens', () => {
		for (const path of ['/login', '/setup', '/welcome']) expect(run(['en-US'], path)).toBe(false);
	});

	it('keeps ?density on the links and marks the current destination', () => {
		history.replaceState(null, '', '/search?density=compact');
		run(['en'], '/search?density=compact');
		expect(document.querySelector('[data-boot-brand]')!.getAttribute('href')).toBe(
			'/search?density=compact'
		);
		expect(document.querySelector('[data-boot-nav]')!.getAttribute('aria-current')).toBe('page');
		expect(document.getElementById('boot-h1')!.hidden).toBe(false);
	});
});

describe('app.html boot script: the nav waits for the UI face', () => {
	let fonts: { check: ReturnType<typeof vi.fn>; load: ReturnType<typeof vi.fn> } | undefined;
	let settle: { resolve: () => void; reject: () => void };

	function boot(loaded: boolean): HTMLElement {
		document.body.innerHTML =
			'<div id="boot"><a data-boot-brand href="/search"></a><nav><a data-boot-nav href="/search"></a></nav><h1 id="boot-h1" hidden></h1></div>';
		Object.defineProperty(navigator, 'languages', { value: ['en'], configurable: true });
		history.replaceState(null, '', '/search');
		fonts = {
			check: vi.fn(() => loaded),
			load: vi.fn(() => new Promise<void>((resolve, reject) => (settle = { resolve, reject })))
		};
		Object.defineProperty(document, 'fonts', { value: fonts, configurable: true });
		new Function(script)();
		return document.querySelector('nav')!;
	}

	afterEach(() => {
		vi.useRealTimers();
		Reflect.deleteProperty(document, 'fonts');
	});

	it('leaves the nav alone when the face is already there', () => {
		const nav = boot(true);
		expect(nav.style.visibility).toBe('');
		expect(fonts!.load).not.toHaveBeenCalled();
	});

	it('hides the nav until the face loads, asking for the Latin face', async () => {
		const nav = boot(false);
		expect(fonts!.check).toHaveBeenCalledWith('1em "Atkinson Hyperlegible Next"', 'Lodestar');
		expect(fonts!.load).toHaveBeenCalledWith('1em "Atkinson Hyperlegible Next"', 'Lodestar');
		expect(nav.style.visibility).toBe('hidden');
		settle.resolve();
		await vi.waitFor(() => expect(nav.style.visibility).toBe(''));
	});

	it('shows the nav when the face fails to load', async () => {
		const nav = boot(false);
		settle.reject();
		await vi.waitFor(() => expect(nav.style.visibility).toBe(''));
	});

	it('shows the nav after 2 s when the face never arrives', () => {
		vi.useFakeTimers();
		const nav = boot(false);
		vi.advanceTimersByTime(1999);
		expect(nav.style.visibility).toBe('hidden');
		vi.advanceTimersByTime(1);
		expect(nav.style.visibility).toBe('');
	});

	it('shows the nav at the first key or pointer press, so Tab can reach the links', () => {
		for (const type of ['keydown', 'pointerdown']) {
			const nav = boot(false);
			document.body.dispatchEvent(new Event(type, { bubbles: true }));
			expect(nav.style.visibility, type).toBe('');
		}
	});

	it('stops listening once the nav is shown', () => {
		const nav = boot(false);
		document.body.dispatchEvent(new Event('keydown', { bubbles: true }));
		nav.style.visibility = 'hidden';
		document.body.dispatchEvent(new Event('pointerdown', { bubbles: true }));
		expect(nav.style.visibility).toBe('hidden');
	});
});
