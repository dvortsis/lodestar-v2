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

	function boot(loaded: boolean, load?: () => Promise<void>): HTMLElement {
		document.body.innerHTML =
			'<div id="boot"><a data-boot-brand href="/search"></a><nav style="font-family: Atkinson Hyperlegible Next, Atkinson Fallback, sans-serif"><a data-boot-nav href="/search"></a></nav><h1 id="boot-h1" hidden></h1></div>';
		Object.defineProperty(navigator, 'languages', { value: ['en'], configurable: true });
		history.replaceState(null, '', '/search');
		fonts = {
			check: vi.fn(() => loaded),
			load: vi.fn(
				load ?? (() => new Promise<void>((resolve, reject) => (settle = { resolve, reject })))
			)
		};
		Object.defineProperty(document, 'fonts', { value: fonts, configurable: true });
		new Function(script)();
		return document.querySelector('nav')!;
	}

	/** Lets every pending promise reaction run; no frame can pass in between. */
	const microtasks = async () => {
		for (let i = 0; i < 5; i++) await Promise.resolve();
	};

	afterEach(() => {
		vi.useRealTimers();
		vi.unstubAllGlobals();
		vi.restoreAllMocks();
		Reflect.deleteProperty(document, 'fonts');
	});

	/** Frames run by hand: each call runs the callbacks queued before it, as a frame would. */
	function frames() {
		const queued: FrameRequestCallback[] = [];
		vi.stubGlobal('requestAnimationFrame', (cb: FrameRequestCallback) => queued.push(cb));
		return () => {
			for (const cb of queued.splice(0)) cb(0);
		};
	}

	/** The laid-out geometry the script reads: where the nav starts (after the brand) and each
	 *  link's width. While the bar's row has the UI face taken out of its font stack, the fallback
	 *  face's sizes (measured wider, tokens.css); otherwise `box`, which starts the same (the face
	 *  is still loading) and is changed by each test. */
	function geometry() {
		const fallback = { left: 151.6, width: 73.5 };
		const box = { ...fallback };
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			const g = document.querySelector('nav')!.parentElement!.style.fontFamily ? fallback : box;
			const r = this.tagName === 'NAV' ? { left: g.left, width: 400 } : { left: 0, width: g.width };
			return {
				...r,
				top: 0,
				right: r.left + r.width,
				bottom: 40,
				height: 40,
				x: r.left,
				y: 0
			} as DOMRect;
		});
		return box;
	}

	it('measures the fallback layout with the UI face taken out of the stack, then puts it back', () => {
		const seen: string[] = [];
		vi.spyOn(HTMLElement.prototype, 'getBoundingClientRect').mockImplementation(function (
			this: HTMLElement
		) {
			seen.push(document.querySelector('nav')!.parentElement!.style.fontFamily);
			return new DOMRect();
		});
		const nav = boot(false);
		expect(seen.length).toBeGreaterThan(0);
		for (const family of seen) expect(family).toBe('"Atkinson Fallback", sans-serif');
		expect(nav.parentElement!.style.fontFamily).toBe('');
	});

	it('shows the nav two frames after the load when the face was already in the layout', async () => {
		// The links are already in the face when the hold is set, though `check` said not loaded.
		const frame = frames();
		const box = geometry();
		box.left = 144.3;
		box.width = 68;
		const nav = boot(false);
		settle.resolve();
		await microtasks();
		frame();
		expect(nav.style.opacity).toBe('0');
		frame();
		expect(nav.style.opacity).toBe('');
	});

	it('leaves the nav alone when the face is already there', () => {
		const nav = boot(true);
		expect(nav.style.opacity).toBe('');
		expect(fonts!.load).not.toHaveBeenCalled();
	});

	it('makes the nav transparent, not hidden, so the links stay in the accessibility tree', () => {
		const nav = boot(false);
		expect(fonts!.check).toHaveBeenCalledWith('1em "Atkinson Hyperlegible Next"', 'Lodestar');
		expect(fonts!.load).toHaveBeenCalledWith('1em "Atkinson Hyperlegible Next"', 'Lodestar');
		expect(nav.style.opacity).toBe('0');
		expect(nav.style.visibility).toBe('');
	});

	it('shows the nav two frames after the face loads, once the swap has been laid out', async () => {
		const nav = boot(false);
		settle.resolve();
		await microtasks();
		expect(nav.style.opacity, 'not in the frame that lays the swap out').toBe('0');
		await vi.waitFor(() => expect(nav.style.opacity).toBe(''));
	});

	it('keeps the nav transparent after the load until the links have left their fallback sizes', async () => {
		const frame = frames();
		const box = geometry();
		const nav = boot(false);
		settle.resolve();
		await microtasks();
		// The face has loaded, but these links are still laid out in the fallback face: the swap's
		// layout hasn't happened yet, so a reveal now would draw them where the swap then moves them.
		for (let i = 0; i < 4; i++) {
			frame();
			expect(nav.style.opacity, `frame ${i}: still in the fallback sizes`).toBe('0');
		}
		// The brand has swapped (the nav starts further left) but the link hasn't: still held.
		box.left = 144.3;
		frame();
		frame();
		expect(nav.style.opacity, 'the brand alone has swapped').toBe('0');
		// The link swaps: that frame draws the move with the nav transparent...
		box.width = 68;
		frame();
		expect(nav.style.opacity, 'not in the frame that lays the swap out').toBe('0');
		// ...and the nav shows in the next one, once the layout has held still for a frame.
		frame();
		expect(nav.style.opacity).toBe('');
	});

	it('waits for the layout to hold still for a frame before showing the nav', async () => {
		const frame = frames();
		const box = geometry();
		const nav = boot(false);
		settle.resolve();
		await microtasks();
		box.left = 144.3;
		box.width = 70;
		frame();
		box.width = 68; // still settling
		frame();
		expect(nav.style.opacity).toBe('0');
		frame();
		expect(nav.style.opacity).toBe('');
	});

	it('still shows the nav by the cap when the links never leave their fallback sizes', async () => {
		vi.useFakeTimers({ toFake: ['setTimeout', 'clearTimeout'] });
		const frame = frames();
		geometry();
		const nav = boot(false);
		settle.resolve();
		await microtasks();
		frame();
		frame();
		expect(nav.style.opacity).toBe('0');
		vi.advanceTimersByTime(2000);
		expect(nav.style.opacity).toBe('');
		frame(); // the frame loop ends once the nav is shown
		frame();
		expect(nav.style.opacity).toBe('');
	});

	it('shows the nav when the face fails to load', async () => {
		const nav = boot(false);
		settle.reject();
		await vi.waitFor(() => expect(nav.style.opacity).toBe(''));
	});

	it('shows the nav after 2 s when the face never arrives', () => {
		vi.useFakeTimers();
		const nav = boot(false);
		vi.advanceTimersByTime(1999);
		expect(nav.style.opacity).toBe('0');
		vi.advanceTimersByTime(1);
		expect(nav.style.opacity).toBe('');
	});

	it('arms the 2 s cap before asking for the face', () => {
		vi.useFakeTimers();
		expect(() =>
			boot(false, () => {
				throw new Error('no font loading here');
			})
		).toThrow();
		const nav = document.querySelector('nav')!;
		expect(nav.style.opacity).toBe('0');
		vi.advanceTimersByTime(2000);
		expect(nav.style.opacity).toBe('');
	});

	it('shows the nav as soon as focus lands in it, so a focused link is seen', () => {
		const nav = boot(false);
		nav.querySelector('a')!.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
		expect(nav.style.opacity).toBe('');
	});

	it('shows the nav once: a later load, focus or cap changes nothing', async () => {
		vi.useFakeTimers();
		const nav = boot(false);
		nav.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
		nav.style.opacity = '0';
		nav.dispatchEvent(new FocusEvent('focusin', { bubbles: true }));
		settle.resolve();
		await microtasks();
		vi.advanceTimersByTime(2000);
		vi.runAllTimers();
		expect(nav.style.opacity).toBe('0');
	});
});
